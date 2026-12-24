(function () {
  "use strict";

  const statusDot = document.getElementById("statusDot");
  const statusText = document.getElementById("statusText");
  const disconnectBox = document.getElementById("disconnectBox");
  const disconnectTitle = document.getElementById("disconnectTitle");
  const installHint = document.getElementById("installHint");
  const disconnectReason = document.getElementById("disconnectReason");
  const startPickerBtn = document.getElementById("startPickerBtn");
  const openGalleryBtn = document.getElementById("openGalleryBtn");
  const actionFeedback = document.getElementById("actionFeedback");
  const bucketXBtn = document.getElementById("bucketXBtn");
  const bucketPinBtn = document.getElementById("bucketPinBtn");
  const xCountBadge = document.getElementById("xCountBadge");
  const pinCountBadge = document.getElementById("pinCountBadge");
  const classifyBtn = document.getElementById("classifyBtn");
  const unclassifiedTotalBadge = document.getElementById("unclassifiedTotalBadge");
  const togglePromptPreviewBtn = document.getElementById("togglePromptPreviewBtn");
  const promptPreviewPanel = document.getElementById("promptPreviewPanel");
  const promptPreviewText = document.getElementById("promptPreviewText");
  const toggleRecentBtn = document.getElementById("toggleRecentBtn");
  const toggleDetailBtn = document.getElementById("toggleDetailBtn");
  const recentPanel = document.getElementById("recentPanel");
  const detailPanel = document.getElementById("detailPanel");
  const recentCount = document.getElementById("recentCount");
  const recentList = document.getElementById("recentList");
  const detailXDir = document.getElementById("detailXDir");
  const detailPinDir = document.getElementById("detailPinDir");
  const detailArchiveDir = document.getElementById("detailArchiveDir");

  let sectionAnchors = {};

  function sendBg(msg) {
    return new Promise((resolve) => {
      if (typeof chrome === "undefined" || !chrome.runtime?.sendMessage) {
        if (msg.type === "RECENT_SAVES") {
          resolve({
            ok: true,
            data: {
              items: [
                {
                  platform: "pinterest",
                  source_id: "517562182171820862",
                  section: "23_핀터레스트(미분류)",
                  section_anchor: "s26-23-핀터레스트-미분류",
                  file_name: "핀터_20261129_820862-pinterest 517562182171820862 Blueprint.png",
                  collection_path:
                    "~/RefClip/collection/23_핀터레스트(미분류)/핀터_20261129_820862-pinterest 517562182171820862 Blueprint.png",
                },
              ],
            },
          });
          return;
        }
        if (msg.type === "LIST_UNCLASSIFIED") {
          resolve({
            ok: true,
            data: {
              collection_root: "~/RefClip/collection",
              archive_dir: "~/RefClip/originals/refclip",
              refgallery_bin: "refgallery",
              x_section: "22_X(미분류)",
              pin_section: "23_핀터레스트(미분류)",
              x_count: 4,
              pin_count: 8,
              total_count: 12,
              items: [],
              target_sections: [],
            },
          });
          return;
        }
        resolve({
          ok: true,
          status: "ready",
          data: {
            collection_root: "~/RefClip/collection",
            archive_dir: "~/RefClip/originals/refclip",
            default_x_section: "22_X(미분류)",
            default_pin_section: "23_핀터레스트(미분류)",
            ffmpeg_ok: true,
            refgallery_ok: true,
            saved_x_count: 290,
            saved_pin_count: 145,
            unclassified_x_count: 4,
            unclassified_pin_count: 8,
            unclassified_total: 12,
          },
        });
        return;
      }
      chrome.runtime.sendMessage(msg, (resp) => {
        if (chrome.runtime.lastError) {
          resolve({ ok: false, message: chrome.runtime.lastError.message });
        } else {
          resolve(resp || { ok: false, message: "응답 없음" });
        }
      });
    });
  }

  function setFeedback(text, isErr = false) {
    actionFeedback.textContent = text || "";
    actionFeedback.className = isErr ? "feedback err" : "feedback";
  }

  function setDrawer(which) {
    const showRecent = which === "recent" && recentPanel.hidden;
    const showDetail = which === "detail" && detailPanel.hidden;
    const showPrompt = which === "prompt" && promptPreviewPanel.hidden;

    recentPanel.hidden = !showRecent;
    detailPanel.hidden = !showDetail;
    promptPreviewPanel.hidden = !showPrompt;
    toggleRecentBtn.setAttribute("aria-expanded", String(showRecent));
    toggleDetailBtn.setAttribute("aria-expanded", String(showDetail));
  }

  toggleRecentBtn.addEventListener("click", () => setDrawer("recent"));
  toggleDetailBtn.addEventListener("click", () => setDrawer("detail"));
  togglePromptPreviewBtn.addEventListener("click", () => setDrawer("prompt"));

  async function copyTextReliable(text) {
    try {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0";
      document.body.appendChild(ta);
      ta.select();
      const ok = document.execCommand("copy");
      ta.remove();
      if (ok) return true;
    } catch {}
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      return false;
    }
  }

  function buildClassifyPrompt(report) {
    const root = report.collection_root || "<collection_root>";
    const archiveDir = report.archive_dir || "<originals_root>/refclip";
    const galleryBin = report.refgallery_bin || "refgallery";
    const sep = root.includes("\\") ? "\\" : "/";
    const items = Array.isArray(report.items) ? report.items : [];
    const targets = Array.isArray(report.target_sections) ? report.target_sections : [];

    const lines = [];
    lines.push("RefClip 으로 모아 둔 미분류 래퍼런스 파일들을 시각적으로 확인해서 기존 폴더 체계에 맞게 분류·정리해 줘.");
    lines.push("");
    lines.push("## 작업 대상");
    lines.push(`- 모아보기 루트: \`${root}\``);
    lines.push(`- X 미분류 (${report.x_count}건): \`${root}${sep}${report.x_section}\``);
    lines.push(`- 핀터레스트 미분류 (${report.pin_count}건): \`${root}${sep}${report.pin_section}\``);
    lines.push(`- 원본 영구 보관 위치: \`${archiveDir}\` (원본은 절대 건드리지 말 것)`);
    lines.push("");
    lines.push(`## 분류할 미분류 파일 목록 (총 ${items.length}건)`);
    items.forEach((it, idx) => {
      const tag = it.platform === "pinterest" ? "PIN" : "X";
      const kind = it.kind === "video" ? (it.has_poster ? "영상+포스터" : "영상") : "이미지";
      const meta = [it.author ? `@${it.author}` : "", it.title || ""].filter(Boolean).join(" · ");
      lines.push(
        `${idx + 1}. [${tag}/${kind}] \`${it.full_path}\`${meta ? ` — ${meta}` : ""}`
      );
    });
    lines.push("");
    lines.push("## 기존 분류 구역 목록 (여기로 우선 배치)");
    targets.forEach((sec) => {
      const note = sec.note ? ` — ${sec.note}` : "";
      lines.push(`- \`${sec.dir}\` (${sec.item_count}건)${note}`);
    });
    lines.push("");
    lines.push("## 정리 규칙");
    lines.push("1. 각 이미지(영상은 같은 이름의 `.jpg` 포스터)를 직접 열어 내용·스타일을 보고 가장 잘 맞는 기존 구역 폴더로 이동해 줘. 기존 구역에 딱 안 맞는 새 주제가 여러 건 모였을 때만 새 구역 추가를 제안해 줘.");
    lines.push("2. 파일 이름은 기존 규칙(`한글설명_핵심키워드-영어원문.확장자`)에 맞춰 읽기 좋게 다듬고, 영어원문 쪽의 `x <작성자> <트윗ID>` / `pinterest <핀ID>` 식별자는 중복 방지용으로 유지해 줘. 영상(`.mp4`)과 짝 포스터(`.jpg`)는 **항상 같은 폴더·같은 줄기 이름**으로 함께 옮겨 줘. 덮어쓰기 금지.");
    lines.push(`3. 이동 후 \`${archiveDir}${sep}ids.tsv\` 와 \`hashes.tsv\` 의 모음 경로도 맞춰 갱신하고, 마지막에 아래 명령으로 모아보기 HTML 을 다시 생성해 줘:`);
    lines.push(`   \`"${galleryBin}" --root "${root}"\``);
    lines.push("4. 끝나면 어떤 파일을 어느 구역으로 옮겼는지 표로 짧게 보고해 줘.");
    return lines.join("\n");
  }

  classifyBtn.addEventListener("click", async () => {
    classifyBtn.disabled = true;
    setFeedback("미분류 파일 목록을 수집해 AI 분류 프롬프트를 만드는 중…");
    try {
      const res = await sendBg({ type: "LIST_UNCLASSIFIED" });
      if (!res?.ok || !res.data) {
        setFeedback(res?.message || "미분류 목록을 읽지 못했습니다", true);
        return;
      }
      const report = res.data;
      if (!report.total_count) {
        setFeedback("미분류 폴더가 비어 있습니다 — 분류할 파일이 없어요!");
        return;
      }
      const prompt = buildClassifyPrompt(report);
      promptPreviewText.value = prompt;
      togglePromptPreviewBtn.hidden = false;
      const copied = await copyTextReliable(prompt);
      if (copied) {
        setFeedback(
          `✓ 미분류 ${report.total_count}건(X ${report.x_count} · 핀터 ${report.pin_count}) AI 분류 프롬프트 복사 완료! AI 채팅창에 바로 Ctrl+V 하세요`
        );
      } else {
        setDrawer("prompt");
        setFeedback("자동 복사에 실패해 아래 상자를 열었습니다 — 전체 선택(Ctrl+A) 후 복사해 주세요", true);
      }
    } finally {
      classifyBtn.disabled = false;
    }
  });

  function renderRecent(items) {
    recentCount.textContent = String(items.length);
    recentList.textContent = "";
    if (!items || items.length === 0) {
      const li = document.createElement("li");
      li.className = "empty";
      li.textContent = "아직 RefClip 으로 저장한 항목이 없습니다";
      recentList.appendChild(li);
      return;
    }

    for (const item of items) {
      const li = document.createElement("li");
      li.className = "recent-row";

      const openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "recent-open";
      openBtn.title = `클릭하면 00_모아보기.html (${item.section}) 으로 바로 이동합니다`;

      const plat = document.createElement("span");
      plat.className = "recent-plat";
      plat.textContent = item.platform === "pinterest" ? "PIN" : "X";

      const name = document.createElement("span");
      name.className = "recent-name";
      name.textContent = item.file_name || item.source_id;

      const go = document.createElement("span");
      go.className = "recent-go";
      go.textContent = "HTML 보기 →";

      openBtn.appendChild(plat);
      openBtn.appendChild(name);
      openBtn.appendChild(go);
      openBtn.addEventListener("click", async () => {
        const anchor = item.section_anchor || sectionAnchors[item.section] || null;
        const res = await sendBg({ type: "OPEN_GALLERY", section_anchor: anchor });
        if (!res?.ok) {
          setFeedback(res?.message || "모아보기 HTML 열기 실패", true);
        }
      });

      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "recent-copy";
      copyBtn.textContent = "경로";
      copyBtn.title = `디스크 경로 복사: ${item.collection_path}`;
      copyBtn.addEventListener("click", async () => {
        if (!item.collection_path) return;
        const ok = await copyTextReliable(item.collection_path);
        setFeedback(ok ? `경로 복사됨: ${item.file_name}` : item.collection_path);
      });

      li.appendChild(openBtn);
      li.appendChild(copyBtn);
      recentList.appendChild(li);
    }
  }

  async function refresh() {
    const ping = await sendBg({ type: "PING" });
    if (!ping?.ok) {
      // 호스트가 살아서 설정 오류를 알려 온 경우다. 다시 설치해도 설정 파일은 고쳐지지 않는다.
      const configError = Boolean(ping?.message?.startsWith("설정 오류"));
      statusDot.className = "dot err";
      statusText.textContent = configError ? "설정 오류" : "연결 끊김";
      disconnectTitle.textContent = configError
        ? "설정 파일을 고친 뒤 다시 열어 주세요"
        : "Native Host 에 연결하지 못했습니다";
      installHint.hidden = configError;
      disconnectBox.hidden = false;
      disconnectReason.textContent = ping?.message || "Native Messaging Host 응답 없음";
      startPickerBtn.disabled = true;
      classifyBtn.disabled = true;
      return;
    }

    disconnectBox.hidden = true;
    statusDot.className = "dot ok";
    const d = ping.data || {};
    const tools = [d.ffmpeg_ok ? "ffmpeg" : null, d.refgallery_ok ? "refgallery" : null]
      .filter(Boolean)
      .join(" · ");
    statusText.textContent = `연결됨${tools ? ` · ${tools}` : ""}`;

    const colRoot = d.collection_root || "";
    const sep = colRoot.includes("\\") ? "\\" : "/";
    const xSec = d.default_x_section || "22_X(미분류)";
    const pinSec = d.default_pin_section || "23_핀터레스트(미분류)";
    if (detailXDir && colRoot) detailXDir.textContent = `${colRoot}${sep}${xSec}`;
    if (detailPinDir && colRoot) detailPinDir.textContent = `${colRoot}${sep}${pinSec}`;
    if (detailArchiveDir && d.archive_dir) detailArchiveDir.textContent = d.archive_dir;

    const ux = Number(d.unclassified_x_count ?? 0);
    const up = Number(d.unclassified_pin_count ?? 0);
    const ut = Number(d.unclassified_total ?? ux + up);
    if (d.unclassified_x_anchor) sectionAnchors["22_X(미분류)"] = d.unclassified_x_anchor;
    else delete sectionAnchors["22_X(미분류)"];
    if (d.unclassified_pin_anchor) sectionAnchors["23_핀터레스트(미분류)"] = d.unclassified_pin_anchor;
    else delete sectionAnchors["23_핀터레스트(미분류)"];
    bucketXBtn.dataset.count = String(ux);
    bucketPinBtn.dataset.count = String(up);
    xCountBadge.textContent = ux > 0 ? `${ux}건 대기 · HTML →` : "비어 있음";
    pinCountBadge.textContent = up > 0 ? `${up}건 대기 · HTML →` : "비어 있음";
    unclassifiedTotalBadge.textContent = `${ut}건`;
    classifyBtn.disabled = ut === 0;

    const recentRes = await sendBg({ type: "RECENT_SAVES", limit: 15 });
    const items = recentRes?.data?.items || [];
    for (const it of items) {
      if (it.section && it.section_anchor) sectionAnchors[it.section] = it.section_anchor;
    }
    renderRecent(items);
  }

  startPickerBtn.addEventListener("click", async () => {
    const res = await sendBg({ type: "START_PICKER_ACTIVE_TAB" });
    if (res?.ok) {
      window.close();
    } else {
      setFeedback(res?.message || "X 또는 핀터레스트 탭에서 실행해 주세요", true);
    }
  });

  openGalleryBtn.addEventListener("click", async () => {
    const res = await sendBg({ type: "OPEN_GALLERY" });
    if (!res?.ok) setFeedback(res?.message || "모아보기 열기 실패", true);
  });

  bucketXBtn.addEventListener("click", async () => {
    if (Number(bucketXBtn.dataset.count || "0") === 0) {
      setFeedback("X (미분류) 폴더가 비어 있어요 — 상단 [모아보기 HTML] 로 전체 컬렉션을 볼 수 있습니다");
      return;
    }
    const res = await sendBg({
      type: "OPEN_GALLERY",
      section_anchor: sectionAnchors["22_X(미분류)"] || null,
    });
    if (!res?.ok) setFeedback(res?.message || "모아보기 열기 실패", true);
  });

  bucketPinBtn.addEventListener("click", async () => {
    if (Number(bucketPinBtn.dataset.count || "0") === 0) {
      setFeedback("핀터레스트 (미분류) 폴더가 비어 있어요 — 상단 [모아보기 HTML] 로 전체 컬렉션을 볼 수 있습니다");
      return;
    }
    const res = await sendBg({
      type: "OPEN_GALLERY",
      section_anchor: sectionAnchors["23_핀터레스트(미분류)"] || null,
    });
    if (!res?.ok) setFeedback(res?.message || "모아보기 열기 실패", true);
  });

  refresh();
})();
