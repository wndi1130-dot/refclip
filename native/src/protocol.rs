//! Chrome Native Messaging 4-byte little-endian length-prefixed JSON 프로토콜.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

/// 들어오는 메시지 최대 크기 (4 MiB).
pub const MAX_INCOMING_BYTES: usize = 4 * 1024 * 1024;
/// 나가는 메시지 최대 크기 (Chrome Native Messaging 호스트 -> 확장 상한 1 MiB).
pub const MAX_OUTGOING_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    #[default]
    Photo,
    Video,
    AnimatedGif,
}

impl MediaKind {
    pub fn is_video_like(&self) -> bool {
        matches!(self, MediaKind::Video | MediaKind::AnimatedGif)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            MediaKind::Photo => "photo",
            MediaKind::Video => "video",
            MediaKind::AnimatedGif => "animated_gif",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IncomingMedia {
    #[serde(default = "default_photo")]
    pub kind: MediaKind,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub fallback_urls: Vec<String>,
    #[serde(default)]
    pub hls_url: Option<String>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

fn default_photo() -> MediaKind {
    MediaKind::Photo
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    Ping {
        #[serde(default)]
        req_id: String,
    },
    ListSections {
        #[serde(default)]
        req_id: String,
    },
    CheckSaved {
        #[serde(default)]
        req_id: String,
        platform: String,
        #[serde(default)]
        ids: Vec<String>,
    },
    SaveItem {
        #[serde(default)]
        req_id: String,
        platform: String,
        #[serde(default)]
        source_url: String,
        #[serde(default)]
        source_id: String,
        #[serde(default)]
        author: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        ko_name: Option<String>,
        #[serde(default)]
        en_name: Option<String>,
        #[serde(default)]
        section: Option<String>,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        rebuild_html: Option<bool>,
        #[serde(default)]
        media: Vec<IncomingMedia>,
    },
    RecentSaves {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    OpenGallery {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        section_anchor: Option<String>,
    },
    RebuildGallery {
        #[serde(default)]
        req_id: String,
    },
    ListUnclassified {
        #[serde(default)]
        req_id: String,
    },
    MoveItems {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        items: Vec<String>,
        target_section: String,
        #[serde(default)]
        rebuild_html: Option<bool>,
    },
    VerifyGallerySession {
        #[serde(default)]
        req_id: String,
        #[serde(default)]
        session_token: String,
        #[serde(default)]
        port: Option<u16>,
    },
}

impl Request {
    pub fn req_id(&self) -> &str {
        match self {
            Request::Ping { req_id }
            | Request::ListSections { req_id }
            | Request::CheckSaved { req_id, .. }
            | Request::SaveItem { req_id, .. }
            | Request::RecentSaves { req_id, .. }
            | Request::OpenGallery { req_id, .. }
            | Request::RebuildGallery { req_id }
            | Request::ListUnclassified { req_id }
            | Request::MoveItems { req_id, .. }
            | Request::VerifyGallerySession { req_id, .. } => req_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionInfo {
    pub dir: String,
    pub title: String,
    pub note: String,
    pub item_count: usize,
    pub anchor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentEntry {
    pub platform: String,
    pub source_id: String,
    pub author: String,
    pub section: String,
    #[serde(default)]
    pub section_anchor: String,
    pub saved_at: String,
    pub file_name: String,
    pub collection_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub req_id: String,
    pub ok: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl Response {
    pub fn ok(
        req_id: impl Into<String>,
        status: impl Into<String>,
        message: impl Into<String>,
        data: serde_json::Value,
    ) -> Self {
        Self {
            req_id: req_id.into(),
            ok: true,
            status: status.into(),
            message: Some(message.into()),
            data: Some(data),
        }
    }

    pub fn err(req_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            req_id: req_id.into(),
            ok: false,
            status: "error".into(),
            message: Some(message.into()),
            data: None,
        }
    }
}

/// 4바이트 리틀엔디언 길이 접두 + UTF-8 JSON 본문을 읽는다.
/// EOF면 `Ok(None)` 을 돌려준다.
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {
        match reader.read(&mut len_buf[got..])? {
            0 if got == 0 => return Ok(None),
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated 4-byte native messaging length prefix",
                ));
            }
            n => got += n,
        }
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "zero-length native messaging frame",
        ));
    }
    if len > MAX_INCOMING_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("incoming message too large: {len} > {MAX_INCOMING_BYTES}"),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// 나가는 응답이 상한을 넘었을 때 대신 보내는 축약 오류 코드.
pub const RESPONSE_TOO_LARGE: &str = "RESPONSE_TOO_LARGE";

fn write_payload<W: Write>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    let len = (bytes.len() as u32).to_le_bytes();
    writer.write_all(&len)?;
    writer.write_all(bytes)?;
    writer.flush()
}

/// 4바이트 리틀엔디언 길이 접두 + UTF-8 JSON 본문을 쓴다.
pub fn write_frame<W: Write>(writer: &mut W, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if bytes.len() > MAX_OUTGOING_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "outgoing message too large: {} > {MAX_OUTGOING_BYTES}",
                bytes.len()
            ),
        ));
    }
    write_payload(writer, &bytes)
}

/// `MAX_OUTGOING_BYTES` 를 절대 넘지 않는 축약 오류 프레임 본문.
///
/// `req_id` 를 잘라 넣어 극단적으로 긴 요청 ID 에서도 상한 아래로 보장한다.
fn compact_too_large_frame(req_id: &str, original_bytes: usize) -> serde_json::Value {
    let rid: String = req_id.chars().take(256).collect();
    serde_json::json!({
        "req_id": rid,
        "ok": false,
        "status": "error",
        "error": RESPONSE_TOO_LARGE,
        "message": format!(
            "응답이 Native Messaging 상한({MAX_OUTGOING_BYTES} bytes)을 넘어 축약했습니다 (원래 {original_bytes} bytes)"
        ),
    })
}

/// 응답 프레임을 보낸다. **상한을 넘는 응답을 조용히 버리지 않는다.**
///
/// 1) 정상 크기면 그대로 전송한다.
/// 2) `MAX_OUTGOING_BYTES` 를 넘으면 목록/항목 데이터를 담지 않은
///    `{ ok: false, status: "error", error: "RESPONSE_TOO_LARGE", ... }` 축약 프레임으로
///    대체해, 확장이 항상 응답을 받고 실패 원인을 알 수 있게 한다.
pub fn write_response<W: Write>(writer: &mut W, resp: &Response) -> io::Result<()> {
    let bytes = serde_json::to_vec(resp)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if bytes.len() <= MAX_OUTGOING_BYTES {
        return write_payload(writer, &bytes);
    }
    let original_len = bytes.len();
    let compact = compact_too_large_frame(&resp.req_id, original_len);
    let compact_bytes = serde_json::to_vec(&compact)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    debug_assert!(compact_bytes.len() <= MAX_OUTGOING_BYTES);
    if compact_bytes.len() > MAX_OUTGOING_BYTES {
        // 이 경로는 도달 불가능하지만, 방어적으로 req_id 없는 최소 프레임을 쓴다.
        let minimal = compact_too_large_frame("", original_len);
        let minimal_bytes = serde_json::to_vec(&minimal)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        return write_payload(writer, &minimal_bytes);
    }
    write_payload(writer, &compact_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip_korean_frame() {
        let resp = Response::ok(
            "req-1",
            "saved",
            "저장 완료: 04_X_글_대표이미지",
            serde_json::json!({"count": 2}),
        );
        let mut buf = Vec::new();
        write_frame(&mut buf, &resp).unwrap();
        let mut cursor = Cursor::new(buf);
        let raw = read_frame(&mut cursor).unwrap().unwrap();
        let decoded: Response = serde_json::from_slice(&raw).unwrap();
        assert_eq!(decoded.req_id, "req-1");
        assert_eq!(
            decoded.message.as_deref(),
            Some("저장 완료: 04_X_글_대표이미지")
        );
        assert!(read_frame(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn oversized_response_falls_back_to_compact_error_frame() {
        // 1 MiB 를 확실히 넘는 목록 데이터
        let huge: Vec<String> = (0..200_000).map(|i| format!("row-{i:08}")).collect();
        let resp = Response::ok(
            "req-huge",
            "ok",
            "거대 목록",
            serde_json::json!({ "items": huge }),
        );
        let mut buf = Vec::new();
        write_response(&mut buf, &resp).unwrap();
        assert!(
            buf.len() <= MAX_OUTGOING_BYTES + 4,
            "frame must stay under the limit: {} bytes",
            buf.len()
        );
        // 프레임 자체를 다시 읽어 구조화 오류인지 확인한다.
        let mut cur = Cursor::new(buf);
        let raw = read_frame(&mut cur).unwrap().unwrap();
        assert!(raw.len() <= MAX_OUTGOING_BYTES);
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["status"], "error");
        assert_eq!(v["error"], RESPONSE_TOO_LARGE);
        assert_eq!(v["req_id"], "req-huge");
        assert!(v["message"].as_str().unwrap().contains("상한"));
    }

    #[test]
    fn oversized_response_with_giant_req_id_stays_under_limit() {
        let giant_req_id = "x".repeat(2 * 1024 * 1024);
        let huge = "y".repeat(2 * 1024 * 1024);
        let resp = Response::ok(
            giant_req_id,
            "ok",
            "거대 메시지",
            serde_json::json!({ "blob": huge }),
        );
        let mut buf = Vec::new();
        write_response(&mut buf, &resp).unwrap();
        assert!(buf.len() <= MAX_OUTGOING_BYTES + 4);
        let mut cur = Cursor::new(buf);
        let raw = read_frame(&mut cur).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["error"], RESPONSE_TOO_LARGE);
        assert!(v["req_id"].as_str().unwrap().chars().count() <= 256);
    }

    #[test]
    fn small_response_is_written_verbatim() {
        let resp = Response::err("r1", "boom");
        let mut buf = Vec::new();
        write_response(&mut buf, &resp).unwrap();
        let mut cur = Cursor::new(buf);
        let raw = read_frame(&mut cur).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["message"], "boom");
        assert!(v.get("error").is_none());
    }

    #[test]
    fn rejects_oversized_and_truncated_frames() {
        let huge = (MAX_INCOMING_BYTES as u32 + 1).to_le_bytes();
        let mut cur = Cursor::new(huge.to_vec());
        assert!(read_frame(&mut cur).is_err());

        let mut trunc = Cursor::new(vec![10, 0, 0, 0, b'{', b'}']);
        assert!(read_frame(&mut trunc).is_err());

        let mut partial_hdr = Cursor::new(vec![1, 2]);
        assert!(read_frame(&mut partial_hdr).is_err());
    }
}
