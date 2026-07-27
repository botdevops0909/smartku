const $ = (id) => document.getElementById(id);
let pendingProduct = null;

function show(message, tone = "neutral") {
  const status = $("status");
  status.className = "status-box is-" + tone;
  status.querySelector("span:last-child").textContent = message;
}

function setConnected(connected) {
  $("connection-pill").classList.toggle("is-connected", !!connected);
  $("connection-label").textContent = connected ? "연결됨" : "연결 안 됨";
  document.body.dataset.connected = connected ? "true" : "false";
}

async function request(message) {
  return chrome.runtime.sendMessage(message);
}

async function refresh() {
  try {
    const state = await request({ type: "status" });
    $("endpoint").value = state.endpoint || "ws://127.0.0.1:18765";
    $("token").value = state.token || "";
    setConnected(state.connected);
    show(
      state.connected
        ? "앱과 연결됐습니다. 상품 상세 페이지에서 바로 수집할 수 있습니다."
        : "앱을 실행하면 자동으로 연결됩니다. 잠시 후 다시 확인해 주세요.",
      state.connected ? "success" : "error"
    );
  } catch (error) {
    setConnected(false);
    show(error.message || String(error), "error");
  }
}

$("toggle-settings").addEventListener("click", () => {
  const body = $("settings-body");
  const opening = body.hidden;
  body.hidden = !opening;
  $("toggle-settings").textContent = opening ? "설정 닫기" : "설정 열기";
  $("toggle-settings").setAttribute("aria-expanded", String(opening));
});

$("toggle-token").addEventListener("click", () => {
  const token = $("token");
  const visible = token.type === "text";
  token.type = visible ? "password" : "text";
  $("toggle-token").textContent = visible ? "보기" : "숨김";
});

$("save").addEventListener("click", async () => {
  const button = $("save");
  button.disabled = true;
  button.textContent = "연결하는 중…";
  show("데스크톱 앱 브리지에 연결하고 있습니다.", "working");
  try {
    const result = await request({ type: "connect", endpoint: $("endpoint").value, token: $("token").value });
    if (!result.ok) throw new Error(result.error);
    show("연결 정보를 저장했습니다. 연결 상태를 확인합니다.", "success");
    setTimeout(refresh, 500);
  } catch (error) {
    setConnected(false);
    show(error.message || String(error), "error");
  } finally {
    button.disabled = false;
    button.textContent = "연결 정보 저장";
  }
});

$("collect").addEventListener("click", async () => {
  const button = $("collect");
  button.disabled = true;
  button.classList.add("is-working");
  $("collect-label").textContent = "상세페이지 전체를 불러오는 중…";
  show("페이지 끝까지 스크롤한 뒤 이미지와 옵션을 수집합니다.", "working");
  try {
    const mode = $("collection-mode").value;
    const result = await request({ type: "collect", mode });
    if (!result.ok) throw new Error(result.error);
    const stats = result.stats || {};
    pendingProduct = result.product;
    $("preview-title").textContent = pendingProduct.title || "상품명 없음";
    $("preview-price").textContent = Number(pendingProduct.price || 0).toLocaleString("ko-KR") + "원";
    $("preview-stats").textContent = "이미지 " + Number(stats.images || 0) + " · 옵션 " + Number(stats.option_items || 0) + " · 상세 " + Number(stats.detail_images || 0);
    $("preview-image").src = pendingProduct.image_url || "";
    $("preview").hidden = false;
    show(
      "수집 내용을 확인한 뒤 ‘앱에 저장’을 눌러주세요.",
      "success"
    );
  } catch (error) {
    show(error.message || String(error), "error");
  } finally {
    button.disabled = false;
    button.classList.remove("is-working");
    $("collect-label").textContent = "현재 페이지 수집하기";
  }
});

function renderDiff(changes) {
  const list = $("diff-list");
  list.innerHTML = "";
  if (!changes.length) {
    const li = document.createElement("li");
    li.textContent = "변경된 항목이 없습니다. 그래도 덮어쓰려면 업데이트를 누르세요.";
    list.appendChild(li);
  }
  changes.forEach((change) => {
    const li = document.createElement("li");
    const truncate = (v) => { v = String(v == null ? "" : v); return v.length > 46 ? v.slice(0, 46) + "…" : v; };
    li.innerHTML = "<b></b><span class='diff-old'></span> → <span class='diff-new'></span>";
    li.querySelector("b").textContent = change.field + " ";
    li.querySelector(".diff-old").textContent = truncate(change.old) || "(없음)";
    li.querySelector(".diff-new").textContent = truncate(change.new);
    list.appendChild(li);
  });
  $("diff").hidden = false;
}

async function saveCollection(confirmed) {
  if (!pendingProduct) return show("먼저 현재 페이지를 수집해 주세요.", "error");
  const button = $("save-collection");
  button.disabled = true;
  button.textContent = "저장 중…";
  try {
    const product = confirmed ? { ...pendingProduct, confirmed: true } : pendingProduct;
    const result = await request({ type: "save_collection", product });
    if (!result.ok) throw new Error(result.error);
    if (result.diff) {
      /* 재수집: 앱이 변경점을 돌려줌 — 사용자 확인 후 '이대로 업데이트'로 재전송 */
      renderDiff(result.changes || []);
      show("변경점을 확인한 뒤 '이대로 업데이트'를 눌러주세요.", "working");
      return;
    }
    show("앱 원본상품에 저장했습니다. 상품번호: " + result.master_id, "success");
    pendingProduct = null;
    $("preview").hidden = true;
    $("diff").hidden = true;
  } catch (error) {
    show(error.message || String(error), "error");
  } finally {
    button.disabled = false;
    button.textContent = "앱에 저장";
  }
}

$("save-collection").addEventListener("click", () => saveCollection(false));
$("diff-apply").addEventListener("click", () => saveCollection(true));
$("diff-cancel").addEventListener("click", () => { $("diff").hidden = true; show("업데이트를 취소했습니다. 기존 상품은 그대로 유지됩니다.", "neutral"); });

chrome.runtime.onMessage.addListener((message) => {
  if (message.type === "bridge_status") {
    setConnected(message.connected);
    show(message.connected ? "앱과 연결됐습니다." : "앱과 연결이 끊어졌습니다.", message.connected ? "success" : "error");
  }
});

refresh();
