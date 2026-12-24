//! 안전한 HTTPS 스트리밍 다운로더 (호스트 화이트리스트 + DNS/SSRF 정책 + 연결 시 IP 검증 고정 + 스트리밍 예산).

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use url::{Host, Url};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const JSON_TIMEOUT: Duration = Duration::from_secs(25);
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(240);
pub const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(800), Duration::from_secs(2)];
pub const MAX_REDIRECT_HOPS: usize = 4;

pub const JSON_MAX_BYTES: u64 = 8 * 1024 * 1024;
pub const MEDIA_MAX_BYTES: u64 = 512 * 1024 * 1024;

const EXACT_ALLOWED_HOSTS: [&str; 6] = [
    "cdn.syndication.twimg.com",
    "pbs.twimg.com",
    "video.twimg.com",
    "ton.twimg.com",
    "api.fxtwitter.com",
    "api.vxtwitter.com",
];

const SUFFIX_ALLOWED_HOSTS: [&str; 4] = [
    ".pinimg.com",
    ".pinterest.com",
    ".pinterest.co.kr",
    ".pinterest.jp",
];

const EXACT_PIN_HOSTS: [&str; 3] = ["pinterest.com", "pinterest.co.kr", "pinterest.jp"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchKind {
    Json,
    Html,
    Media,
}

impl FetchKind {
    pub fn timeout(self) -> Duration {
        match self {
            FetchKind::Json | FetchKind::Html => JSON_TIMEOUT,
            FetchKind::Media => MEDIA_TIMEOUT,
        }
    }

    pub fn max_bytes(self) -> u64 {
        match self {
            FetchKind::Json | FetchKind::Html => JSON_MAX_BYTES,
            FetchKind::Media => MEDIA_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    DisallowedHost(String),
    BudgetExceeded(String),
    Timeout,
    Network(String),
    Sink(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::DisallowedHost(u) => write!(f, "허용되지 않은 호스트: {u}"),
            NetError::BudgetExceeded(m) => write!(f, "{m}"),
            NetError::Timeout => write!(f, "요청 시간 초과"),
            NetError::Network(m) => write!(f, "네트워크 오류: {m}"),
            NetError::Sink(m) => write!(f, "쓰기 오류: {m}"),
        }
    }
}

pub trait HttpFetcher {
    fn get(&self, url: &str, kind: FetchKind, sink: &mut dyn Write) -> Result<u16, NetError>;
}

/// 공용 인터넷(외부) 주소인가? SSRF 방어용 판정.
/// 루프백·사설(RFC1918)·링크로컬(169.254.0.0/16)·IPv6 ULA/루프백·IPv4-mapped IPv6 는 모두 거부한다.
pub fn ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => ipv4_is_public(v4),
        IpAddr::V6(v6) => ipv6_is_public(v6),
    }
}

fn ipv4_is_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 0.0.0.0/8 ("this network"), 루프백·사설·링크로컬·브로드캐스트·멀티캐스트·문서 대역 차단.
    if o[0] == 0
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
    {
        return false;
    }
    // 100.64.0.0/10 (CGNAT)
    if o[0] == 100 && (o[1] & 0b1100_0000) == 0b0100_0000 {
        return false;
    }
    // 192.0.0.0/24 (IETF protocol assignments)
    if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        return false;
    }
    // TEST-NET-1/2/3
    if o[0] == 192 && o[1] == 0 && o[2] == 2 {
        return false;
    }
    if o[0] == 198 && o[1] == 51 && o[2] == 100 {
        return false;
    }
    if o[0] == 203 && o[1] == 0 && o[2] == 113 {
        return false;
    }
    // 198.18.0.0/15 (benchmarking)
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        return false;
    }
    // 240.0.0.0/4 (reserved) + 255.255.255.255
    if o[0] >= 240 {
        return false;
    }
    true
}

fn ipv6_is_public(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    // IPv4-mapped(::ffff:a.b.c.d) 및 IPv4-compatible(::a.b.c.d) 는 사설 IPv4 를 숨길 수 있어 차단.
    if ip.to_ipv4_mapped().is_some() || seg[0..6] == [0; 6] {
        return false;
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    // fc00::/7 ULA, fe80::/10 link-local, fec0::/10 site-local
    if (seg[0] & 0xFE00) == 0xFC00 || (seg[0] & 0xFFC0) == 0xFE80 || (seg[0] & 0xFFC0) == 0xFEC0 {
        return false;
    }
    // 글로벌 유니캐스트(2000::/3) 만 허용 (64:ff9b:: NAT64, 100:: discard 등 특수 대역 원천 차단).
    if (seg[0] & 0xE000) != 0x2000 {
        return false;
    }
    // 2001::/23 (Teredo, benchmarking, ORCHID), 2001:db8::/32 (문서), 2002::/16 (6to4), 3fff::/20 (문서 RFC 9637) 차단.
    if seg[0] == 0x2001 && ((seg[1] & 0xFE00) == 0 || seg[1] == 0x0db8) {
        return false;
    }
    if seg[0] == 0x2002 {
        return false;
    }
    if seg[0] == 0x3fff && seg[1] <= 0x0fff {
        return false;
    }
    true
}

/// 호스트 이름이 허용 목록(정확/서브도메인)에 있는지 검사한다(스킴·포트 검사는 `url_allowed` 담당).
fn host_in_allowlist(host: &str) -> bool {
    if EXACT_ALLOWED_HOSTS.contains(&host) {
        return true;
    }
    if EXACT_PIN_HOSTS.contains(&host) {
        return true;
    }
    SUFFIX_ALLOWED_HOSTS
        .iter()
        .any(|suf| host.ends_with(suf) && host.len() > suf.len() && !host.starts_with('.'))
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(d) => {
            d.eq_ignore_ascii_case("localhost") || d.eq_ignore_ascii_case("localhost.")
        }
        Host::Ipv4(v4) => v4.is_loopback(),
        Host::Ipv6(v6) => v6.is_loopback(),
    }
}

/// 요청 단위·HLS 단위로 공유되는 스트리밍 전송 바이트 예산 (`P1-08`).
#[derive(Debug)]
pub struct TransferBudget {
    spent: AtomicU64,
    limit: u64,
}

impl TransferBudget {
    pub fn new(limit: u64) -> Self {
        Self {
            spent: AtomicU64::new(0),
            limit,
        }
    }

    pub fn spent(&self) -> u64 {
        self.spent.load(Ordering::Acquire)
    }

    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.spent())
    }

    /// 전송 직전 `n` 바이트를 원자적으로 차감한다(상한 초과 시 실패하며 누적치는 그대로 유지).
    pub fn try_consume(&self, n: u64) -> bool {
        if n == 0 {
            return true;
        }
        loop {
            let cur = self.spent.load(Ordering::Acquire);
            let Some(next) = cur.checked_add(n).filter(|&next| next <= self.limit) else {
                return false;
            };
            if self
                .spent
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    /// 전송 직전 `n` 바이트를 차감한다. 남은 예산이 `n` 보다 작아도 예산을 끝까지(`spent == limit`)
    /// 소진시킨 뒤 `false` 를 반환해, 이후 폴백·재시도가 잔여 바이트를 보고 계속 도는 우회를 차단한다 (`P1-R2-02`).
    pub fn try_consume_or_exhaust(&self, n: u64) -> bool {
        if n == 0 {
            return self.remaining() > 0;
        }
        loop {
            let cur = self.spent.load(Ordering::Acquire);
            let within = cur.checked_add(n).is_some_and(|v| v <= self.limit);
            let next = if within { cur + n } else { self.limit };
            if self
                .spent
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return within;
            }
        }
    }
}

/// 단일 항목 상한과 하나 이상의 공유 스트리밍 예산(`TransferBudget`)을 쓰는 중 실시간 강제하는 `Write` 래퍼 (`P1-08`).
pub struct BudgetedWriter<W: Write> {
    inner: W,
    item_written: u64,
    item_limit: u64,
    item_err: &'static str,
    budgets: Vec<(Arc<TransferBudget>, &'static str)>,
}

impl<W: Write> BudgetedWriter<W> {
    pub fn new(
        inner: W,
        item_limit: u64,
        item_err: &'static str,
        budgets: Vec<(Arc<TransferBudget>, &'static str)>,
    ) -> Self {
        Self {
            inner,
            item_written: 0,
            item_limit,
            item_err,
            budgets,
        }
    }

    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for BudgetedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len() as u64;
        let next_item = self
            .item_written
            .checked_add(len)
            .filter(|&v| v <= self.item_limit)
            .ok_or_else(|| io::Error::other(self.item_err))?;
        for (budget, msg) in &self.budgets {
            if !budget.try_consume_or_exhaust(len) {
                return Err(io::Error::other(*msg));
            }
        }
        self.inner.write_all(buf)?;
        self.item_written = next_item;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// HTTP 메타데이터·HLS·미디어·폴백 등 요청의 모든 네트워크 전송을 단일 공유 예산으로 묶는 래퍼 (`P1-R2-02`).
pub struct BudgetedHttpFetcher<'a> {
    inner: &'a dyn HttpFetcher,
    budget: Arc<TransferBudget>,
}

impl<'a> BudgetedHttpFetcher<'a> {
    pub fn new(inner: &'a dyn HttpFetcher, budget: Arc<TransferBudget>) -> Self {
        Self { inner, budget }
    }
}

struct FetchBudgetSink<'a> {
    inner: &'a mut dyn Write,
    budget: &'a TransferBudget,
    hit: bool,
}

impl Write for FetchBudgetSink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len() as u64;
        if !self.budget.try_consume_or_exhaust(len) {
            self.hit = true;
            return Err(io::Error::other(
                "요청 전체 전송 용량 상한(1 GiB)을 넘었습니다",
            ));
        }
        self.inner.write_all(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl HttpFetcher for BudgetedHttpFetcher<'_> {
    fn get(&self, url: &str, kind: FetchKind, sink: &mut dyn Write) -> Result<u16, NetError> {
        if self.budget.remaining() == 0 {
            return Err(NetError::BudgetExceeded(
                "요청 전체 전송 용량 상한(1 GiB)을 넘었습니다".into(),
            ));
        }
        let mut guarded = FetchBudgetSink {
            inner: sink,
            budget: &self.budget,
            hit: false,
        };
        match self.inner.get(url, kind, &mut guarded) {
            Ok(st) => Ok(st),
            Err(_) if guarded.hit => Err(NetError::BudgetExceeded(
                "요청 전체 전송 용량 상한(1 GiB)을 넘었습니다".into(),
            )),
            Err(e) => Err(e),
        }
    }
}

/// DNS 해석 결과가 비어 있지 않고 모두 공용 IP 인지 확인한다 (`P2-02` fail-closed).
fn dns_resolves_public(host: &str, port: u16) -> bool {
    resolve_verified_addrs(host, port, false).is_ok()
}

fn filter_resolved_addrs<I: IntoIterator<Item = SocketAddr>>(
    host: &str,
    addrs: I,
    allow_loopback: bool,
) -> Result<Vec<SocketAddr>, String> {
    let mut verified = Vec::new();
    for addr in addrs {
        let ok = ip_is_public(addr.ip()) || (allow_loopback && addr.ip().is_loopback());
        if !ok {
            return Err(format!("허용되지 않는 IP 주소로 해석됨: {}", addr.ip()));
        }
        verified.push(addr);
    }
    if verified.is_empty() {
        return Err(format!("DNS 응답이 비어 있음({host})"));
    }
    Ok(verified)
}

/// 호스트를 해석해 모든 주소가 공용 IP(`allow_loopback` 이면 루프백 포함)인지 검증한다.
pub fn resolve_verified_addrs(
    host: &str,
    port: u16,
    allow_loopback: bool,
) -> Result<Vec<SocketAddr>, String> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS 해석 실패({host}): {e}"))?;
    filter_resolved_addrs(host, addrs, allow_loopback)
}

#[derive(Debug)]
struct VerifiedResolver {
    allow_loopback: bool,
}

impl VerifiedResolver {
    fn resolve_with<F>(&self, host: &str, lookup: F) -> Result<ResolvedSocketAddrs, ureq::Error>
    where
        F: FnOnce() -> Result<ResolvedSocketAddrs, ureq::Error>,
    {
        let addrs = lookup()?;
        let ok_list = filter_resolved_addrs(host, addrs.iter().copied(), self.allow_loopback)
            .map_err(|_| ureq::Error::HostNotFound)?;
        let mut verified = self.empty();
        for addr in ok_list {
            verified.push(addr);
        }
        if verified.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(verified)
    }
}

impl Resolver for VerifiedResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or("");
        self.resolve_with(host, || {
            DefaultResolver::default().resolve(uri, config, timeout)
        })
    }
}

/// URL 의 호스트가 안전한 허용 목록에 속하는지 검사한다.
/// - 프로덕션에서는 오직 `https://` + 포트 없음 + `@` 없음 + 허용 도메인만 통과.
/// - 허용 도메인이라도 DNS 가 루프백·사설·링크로컬로 풀리면 거부한다(SSRF 방어).
/// - `allow_loopback` 이 켜진 테스트 모드에서는 `http://127.0.0.1:<port>/...` 도 허용.
pub fn url_allowed(url: &str, allow_loopback: bool) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(host) = parsed.host() else {
        return false;
    };
    // 끝 점(trailing dot) 표기로 허용 목록을 우회하지 못하게 원문 기준으로도 거부.
    if parsed.host_str().map(|h| h.ends_with('.')).unwrap_or(true) {
        return false;
    }
    let loopback = is_loopback_host(&host);
    if allow_loopback && loopback {
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return false;
        }
        // 테스트 루프백 서버는 반드시 명시적이고 유효한 포트를 쓴다.
        return parsed.port().map(|p| p != 0).unwrap_or(false);
    }
    if parsed.scheme() != "https" {
        return false;
    }
    if parsed.port().is_some() {
        return false;
    }
    let host_lower = match &host {
        Host::Domain(d) => d.to_ascii_lowercase(),
        Host::Ipv4(v4) => v4.to_string(),
        Host::Ipv6(v6) => v6.to_string(),
    };
    if !host_in_allowlist(&host_lower) {
        return false;
    }
    dns_resolves_public(&host_lower, 443)
}

/// 리다이렉트 Location 을 현재 URL 기준으로 절대 URL 로 해석한다.
fn resolve_redirect(base: &str, loc: &str) -> Option<String> {
    let base = Url::parse(base).ok()?;
    let joined = base.join(loc.trim()).ok()?;
    Some(joined.to_string())
}

pub struct UreqClient {
    agent: ureq::Agent,
    allow_loopback: bool,
}

impl UreqClient {
    pub fn new(allow_loopback: bool) -> Self {
        let cfg = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build();
        // P2-02: 실제 연결 소켓 주소 해석 단계까지 VerifiedResolver 를 결합해 DNS 리바인딩(TOCTOU)을 차단한다.
        let agent = ureq::Agent::with_parts(
            cfg,
            DefaultConnector::default(),
            VerifiedResolver { allow_loopback },
        );
        Self {
            agent,
            allow_loopback,
        }
    }
}

impl HttpFetcher for UreqClient {
    fn get(&self, url: &str, kind: FetchKind, sink: &mut dyn Write) -> Result<u16, NetError> {
        let mut current = url.to_string();
        for _hop in 0..=MAX_REDIRECT_HOPS {
            if !url_allowed(&current, self.allow_loopback) {
                return Err(NetError::DisallowedHost(current));
            }
            let mut req = self.agent.get(&current);
            let lower = current.to_ascii_lowercase();
            if lower.contains("pinimg.com") || lower.contains("pinterest.") {
                req = req.header("Referer", "https://www.pinterest.com/");
            } else if lower.contains("twimg.com") {
                req = req.header("Referer", "https://x.com/");
            }
            let resp = req
                .config()
                .timeout_global(Some(kind.timeout()))
                .build()
                .call()
                .map_err(|e| match e {
                    ureq::Error::Timeout(_) => NetError::Timeout,
                    other => NetError::Network(other.to_string()),
                })?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                    if let Some(next) = resolve_redirect(&current, loc) {
                        // 다음 홉도 동일한 정책으로 검사한다.
                        if !url_allowed(&next, self.allow_loopback) {
                            return Err(NetError::DisallowedHost(next));
                        }
                        current = next;
                        continue;
                    }
                }
                return Ok(status);
            }
            if status != 200 {
                return Ok(status);
            }
            let mut body = resp.into_body();
            let mut reader = body.with_config().limit(kind.max_bytes()).reader();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        sink.write_all(&buf[..n])
                            .map_err(|e| NetError::Sink(e.to_string()))?;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                        return Err(NetError::Timeout);
                    }
                    Err(e) => return Err(NetError::Network(e.to_string())),
                }
            }
            return Ok(200);
        }
        Err(NetError::Network("리다이렉트 횟수 초과".into()))
    }
}

/// 5xx 또는 일시적 네트워크 오류 시 짧은 백오프로 최대 2회 재시도.
pub fn fetch_with_retry<S: Write>(
    client: &dyn HttpFetcher,
    url: &str,
    kind: FetchKind,
    fresh: &mut dyn FnMut() -> Result<S, String>,
) -> Result<(u16, S), String> {
    let mut attempt = 0usize;
    loop {
        let mut sink = fresh()?;
        let reason = match client.get(url, kind, &mut sink) {
            Ok(200) => return Ok((200, sink)),
            Ok(st) if st >= 500 || st == 429 => format!("HTTP {st}"),
            Ok(st) => return Ok((st, sink)),
            Err(NetError::DisallowedHost(u)) => return Err(format!("허용되지 않은 호스트: {u}")),
            Err(NetError::BudgetExceeded(m)) => return Err(m),
            Err(NetError::Sink(m)) => return Err(format!("쓰기 오류: {m}")),
            Err(NetError::Timeout) => "시간 초과".to_string(),
            Err(NetError::Network(m)) => format!("네트워크 오류: {m}"),
        };
        drop(sink);
        match RETRY_DELAYS.get(attempt) {
            Some(d) => {
                std::thread::sleep(*d);
                attempt += 1;
            }
            None => return Err(format!("{reason} (재시도 {attempt}회 실패)")),
        }
    }
}

pub fn fetch_bytes(
    client: &dyn HttpFetcher,
    url: &str,
    kind: FetchKind,
) -> Result<(u16, Vec<u8>), String> {
    fetch_with_retry(client, url, kind, &mut || Ok(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_blocks_ssrf_and_allows_x_pinterest() {
        assert!(url_allowed(
            "https://pbs.twimg.com/media/A.jpg?name=orig",
            false
        ));
        assert!(url_allowed(
            "https://video.twimg.com/ext_tw_video/1/vid/a.mp4",
            false
        ));
        assert!(url_allowed(
            "https://cdn.syndication.twimg.com/tweet-result?id=1&token=a",
            false
        ));
        assert!(url_allowed("https://api.fxtwitter.com/status/123", false));
        assert!(url_allowed(
            "https://i.pinimg.com/originals/aa/bb/cc/x.png",
            false
        ));
        assert!(url_allowed(
            "https://v1.pinimg.com/videos/iht/hls/aa/bb/cc/x.m3u8",
            false
        ));
        assert!(url_allowed("https://www.pinterest.com/pin/12345/", false));
        assert!(url_allowed("https://kr.pinterest.com/pin/12345/", false));

        assert!(!url_allowed("http://i.pinimg.com/originals/a.jpg", false));
        assert!(!url_allowed("https://evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com.evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com@evil.com/a.jpg", false));
        assert!(!url_allowed("https://i.pinimg.com:8443/a.jpg", false));
        assert!(!url_allowed("http://127.0.0.1:8080/a.jpg", false));
        assert!(url_allowed("http://127.0.0.1:8080/a.jpg", true));
        assert!(!url_allowed("http://127.0.0.1:8080@evil.com/a.jpg", true));
    }

    #[test]
    fn rejects_private_loopback_and_mapped_ips() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.3.4",
            "192.168.1.9",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "198.18.0.1",
            "255.255.255.255",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            let ip: IpAddr = ip.parse().expect("ip");
            assert!(!ip_is_public(ip), "{ip} must be rejected");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111"] {
            let ip: IpAddr = ip.parse().expect("ip");
            assert!(ip_is_public(ip), "{ip} must be allowed");
        }
    }

    #[test]
    fn rejects_trailing_dot_and_non_http_schemes() {
        assert!(!url_allowed("https://pbs.twimg.com./media/A.jpg", false));
        assert!(!url_allowed("file:///C:/Windows/win.ini", false));
        assert!(!url_allowed("ftp://pbs.twimg.com/a.jpg", false));
        assert!(!url_allowed("javascript:alert(1)", false));
        assert!(!url_allowed("", false));
        assert!(!url_allowed("not a url", false));
    }

    #[test]
    fn unresolvable_dns_and_private_resolution_fail_closed() {
        // P2-02: DNS 해석이 실패한 도메인을 통과시켜서는 안 된다.
        assert!(!dns_resolves_public(
            "nonexistent.invalid.refclip.local",
            443
        ));
        assert!(!url_allowed(
            "https://nonexistent.invalid.refclip.local/a.jpg",
            false
        ));
        assert!(resolve_verified_addrs("127.0.0.1", 443, false).is_err());
        assert!(resolve_verified_addrs("127.0.0.1", 8080, true).is_ok());

        // P1-08: 스트리밍 전송 예산이 전송 도중 초과되면 즉시 중단된다.
        let budget = Arc::new(TransferBudget::new(10));
        let mut writer = BudgetedWriter::new(
            Vec::new(),
            100,
            "item cap",
            vec![(Arc::clone(&budget), "request cap")],
        );
        assert!(writer.write_all(b"123456").is_ok());
        assert_eq!(budget.spent(), 6);
        assert!(writer.write_all(b"78901").is_err());
        assert_eq!(budget.spent(), 10);
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn reserved_ipv4_ipv6_ranges_and_rebinding_resolver_fail_closed() {
        // P2-R2-02: 0.0.0.0/8, 64:ff9b::, 2001:db8::, 2002::, ::ffff:127.0.0.1 등은 모두 비공인 차단.
        for bad in [
            "0.0.0.0",
            "0.10.20.30",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "64:ff9b::127.0.0.1",
            "100::1",
            "2001:db8::1",
            "2001::1",
            "2002:7f00:1::1",
            "3fff::1",
            "3fff:0fff:ffff::1",
            "fc00::1",
            "fe80::1",
        ] {
            let ip: IpAddr = bad.parse().unwrap();
            assert!(!ip_is_public(ip), "expected non-public: {bad}");
        }
        assert!(ip_is_public("1.1.1.1".parse().unwrap()));
        assert!(ip_is_public("2606:4700:4700::1111".parse().unwrap()));
        assert!(ip_is_public("3fff:1000::1".parse().unwrap()));

        // 공인 IP + 사설 IP 혼재 응답은 fail-closed.
        let mixed = [
            SocketAddr::new("1.1.1.1".parse().unwrap(), 443),
            SocketAddr::new("127.0.0.1".parse().unwrap(), 443),
        ];
        assert!(filter_resolved_addrs("pbs.twimg.com", mixed, false).is_err());

        // DNS rebinding 시뮬레이션: 연결 시점 해석이 루프백으로 바뀌면 VerifiedResolver 가 거부한다.
        let vr = VerifiedResolver {
            allow_loopback: false,
        };
        let mut rebound = vr.empty();
        rebound.push(SocketAddr::new("127.0.0.1".parse().unwrap(), 443));
        assert!(vr.resolve_with("pbs.twimg.com", || Ok(rebound)).is_err());

        // 실제 루프백 HTTP 서버도 allow_loopback=false 클라이언트에서 차단된다.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let client = UreqClient::new(false);
        let err = client
            .get(
                &format!("http://127.0.0.1:{port}/a.jpg"),
                FetchKind::Media,
                &mut Vec::new(),
            )
            .unwrap_err();
        assert!(matches!(err, NetError::DisallowedHost(_)), "{err:?}");
    }

    #[test]
    fn budgeted_fetcher_halts_retries_when_remaining_byte_overflows() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtOrd};

        struct GreedyFetcher(AtOrdCount);
        struct AtOrdCount(AtomicUsize);
        impl HttpFetcher for GreedyFetcher {
            fn get(
                &self,
                _url: &str,
                _kind: FetchKind,
                sink: &mut dyn Write,
            ) -> Result<u16, NetError> {
                self.0 .0.fetch_add(1, AtOrd::SeqCst);
                sink.write_all(&[0x41; 64])
                    .map_err(|e| NetError::Sink(e.to_string()))?;
                Ok(200)
            }
        }

        // P1-R2-02: 잔여 1바이트 상태에서 64바이트 청크가 오면 잔량을 0으로 소진하고 재시도 0회로 즉시 중단한다.
        let budget = Arc::new(TransferBudget::new(10));
        assert!(budget.try_consume_or_exhaust(9));
        assert_eq!(budget.remaining(), 1);
        let raw = GreedyFetcher(AtOrdCount(AtomicUsize::new(0)));
        let wrapped = BudgetedHttpFetcher::new(&raw, Arc::clone(&budget));
        let err =
            fetch_bytes(&wrapped, "https://pbs.twimg.com/x.jpg", FetchKind::Media).unwrap_err();
        assert!(err.contains("상한"), "{err}");
        assert_eq!(budget.remaining(), 0);
        assert_eq!(raw.0 .0.load(AtOrd::SeqCst), 1, "예산 소진 시 재시도 금지");
        assert!(fetch_bytes(&wrapped, "https://pbs.twimg.com/y.jpg", FetchKind::Media).is_err());
        assert_eq!(
            raw.0 .0.load(AtOrd::SeqCst),
            1,
            "잔량 0 이후 네트워크 호출 0회"
        );
    }

    #[test]
    fn resolves_redirects_against_base() {
        assert_eq!(
            resolve_redirect("https://pbs.twimg.com/a/b", "/x/y.jpg").as_deref(),
            Some("https://pbs.twimg.com/x/y.jpg")
        );
        assert_eq!(
            resolve_redirect("https://pbs.twimg.com/a/b", "c.jpg").as_deref(),
            Some("https://pbs.twimg.com/a/c.jpg")
        );
        assert_eq!(
            resolve_redirect("https://pbs.twimg.com/a/b", "https://evil.com/x").as_deref(),
            Some("https://evil.com/x")
        );
    }
}
