const DEFAULTS = { endpoint: "ws://127.0.0.1:18765", token: "" };
let socket = null;
let reconnectTimer = null;
let connecting = null;
const pendingCollections = new Map();

async function config() {
  return { ...DEFAULTS, ...(await chrome.storage.local.get(DEFAULTS)) };
}

async function socketStatus() {
  return { connected: socket && socket.readyState === WebSocket.OPEN };
}

async function connect() {
  const { endpoint, token } = await config();
  if (socket && socket.readyState === WebSocket.OPEN) return;
  if (connecting) return connecting;
  if (reconnectTimer) clearTimeout(reconnectTimer);
  connecting = new Promise((resolve, reject) => {
    const ws = new WebSocket(endpoint.trim());
    socket = ws;
    ws.onopen = () => {
      ws.send(JSON.stringify(token.trim()
        ? { type: "hello", token: token.trim() }
        : { type: "pair_request" }));
      connecting = null;
      notifyPopup();
      resolve();
    };
    ws.onmessage = (event) => {
      try {
        const message = JSON.parse(event.data);
        if ((message.type === "collection_saved" || message.type === "collection_diff" || message.type === "error") && message.request_id && pendingCollections.has(message.request_id)) {
          const pending = pendingCollections.get(message.request_id);
          pendingCollections.delete(message.request_id);
          clearTimeout(pending.timer);
          if (message.type === "error") pending.reject(new Error(message.message || "상품 저장에 실패했습니다."));
          else pending.resolve(message); /* collection_saved 또는 collection_diff */
          return;
        }
        if (message.type === "pair_token" && message.token) {
          chrome.storage.local.set({ token: message.token }).then(notifyPopup);
        }
        handleBridgeMessage(message);
      }
      catch (_) { /* malformed bridge messages are ignored */ }
    };
    ws.onclose = () => {
      const wasConnecting = !!connecting;
      if (socket === ws) socket = null;
      connecting = null;
      notifyPopup();
      if (wasConnecting) reject(new Error("데스크톱 앱 브리지에 연결하지 못했습니다."));
      reconnectTimer = setTimeout(() => connect().catch(() => {}), 3000);
    };
    ws.onerror = () => ws.close();
  });
  return connecting;
}

function send(message) {
  if (!socket || socket.readyState !== WebSocket.OPEN) throw new Error("앱 브리지에 연결되어 있지 않습니다.");
  socket.send(JSON.stringify(message));
}

function sendCollection(product) {
  const requestId = crypto.randomUUID();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      pendingCollections.delete(requestId);
      reject(new Error("앱의 상품 저장 응답이 없습니다. 앱 연결을 확인해 주세요."));
    }, 15000);
    pendingCollections.set(requestId, { resolve, reject, timer });
    try {
      send({ type: "collection_result", request_id: requestId, product });
    } catch (error) {
      clearTimeout(timer);
      pendingCollections.delete(requestId);
      reject(error);
    }
  });
}

async function activeTab() {
  const [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
  if (!tab || !tab.id) throw new Error("활성 Chrome 탭을 찾을 수 없습니다.");
  return tab;
}

const AMAZON_PRODUCT_DOMAINS = new Set([
  "amazon.com", "amazon.ca", "amazon.com.mx", "amazon.com.br", "amazon.co.uk",
  "amazon.de", "amazon.fr", "amazon.it", "amazon.es", "amazon.nl", "amazon.se",
  "amazon.pl", "amazon.com.be", "amazon.co.jp", "amazon.in", "amazon.com.au",
  "amazon.sg", "amazon.ae", "amazon.sa", "amazon.eg", "amazon.com.tr"
]);

function hostMatches(host, domain) {
  return host === domain || host.endsWith(`.${domain}`);
}

function activeProductSource(urlValue) {
  let host = "";
  try { host = new URL(urlValue).hostname.toLowerCase().replace(/^www\./, ""); } catch (_) { return null; }
  if ([...AMAZON_PRODUCT_DOMAINS].some((domain) => hostMatches(host, domain))) {
    return { source: "Amazon", type: "구매대행" };
  }
  if (hostMatches(host, "shopping.naver.com") || hostMatches(host, "smartstore.naver.com")) {
    return { source: "네이버", type: "리셀" };
  }
  return null;
}

async function collectActiveTab(mode = "new") {
  const tab = await activeTab();
  if (!/^https?:/i.test(tab.url || "")) throw new Error("일반 웹사이트 상품 페이지에서만 수집할 수 있습니다.");
  const activeSource = activeProductSource(tab.url);
  if (!activeSource) {
    throw new Error("상품 수집은 Amazon(구매대행)과 네이버(리셀) 상세페이지만 지원합니다. 도매매 위탁 수집은 앱의 원본상품 화면을 이용해 주세요.");
  }
  try {
    return await chrome.tabs.sendMessage(tab.id, { type: "collect_page", mode });
  } catch (_) {
    /* 확장을 설치한 뒤 이미 열려 있던 탭도 바로 수집할 수 있도록 한 번 주입한다. */
    await chrome.scripting.executeScript({ target: { tabId: tab.id }, files: ["collector.js"] });
    return await chrome.tabs.sendMessage(tab.id, { type: "collect_page", mode });
  }
}

/* ── 판매자센터/WING 주문 엑셀 수집 ─────────────────────────── */
const ORDER_PAGES = {
  "스마트스토어": {
    match: "*://sell.smartstore.naver.com/*",
    open: "https://sell.smartstore.naver.com/#/naverpay/sale/delivery"
  },
  "쿠팡": {
    match: "*://wing.coupang.com/*",
    open: "https://wing.coupang.com/tenants/sfl-portal/delivery/management"
  }
};

function waitTabComplete(tabId, timeoutMs = 20000) {
  return new Promise((resolve) => {
    const timer = setTimeout(done, timeoutMs);
    function done() {
      clearTimeout(timer);
      chrome.tabs.onUpdated.removeListener(listener);
      resolve();
    }
    function listener(id, info) { if (id === tabId && info.status === "complete") done(); }
    chrome.tabs.get(tabId).then((t) => {
      if (t.status === "complete") done();
      else chrome.tabs.onUpdated.addListener(listener);
    }).catch(done);
  });
}

/* 페이지 컨텍스트에서 로그인 세션(쿠키)으로 주문 엑셀 다운로드를 시도한다.
   내부 엔드포인트는 판매자센터 개편 시 바뀔 수 있다(2026-07 기준) — 실패 시
   해당 페이지를 열어 두므로 수동 엑셀 다운로드 → 앱 [엑셀 가져오기]로 이어진다. */
async function fetchOrdersExcelInPage(market) {
  function toBase64(buf) {
    const bytes = new Uint8Array(buf);
    let bin = "";
    for (let i = 0; i < bytes.length; i += 32768) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 32768));
    }
    return btoa(bin);
  }
  const now = new Date();
  const to = now.toISOString().slice(0, 10);
  const from = new Date(now.getTime() - 30 * 86400000).toISOString().slice(0, 10);
  const candidates = market === "스마트스토어"
    ? [
        { url: "/api/naverpay/sale/order/excel?searchStartDate=" + from + "&searchEndDate=" + to, method: "GET" },
        { url: "/api/naverpay/sale/download/orders", method: "POST", body: { searchStartDate: from, searchEndDate: to } }
      ]
    : [
        { url: "/tenants/sfl-portal/delivery/api/excel/download?createdAtFrom=" + from + "&createdAtTo=" + to, method: "GET" },
        { url: "/tenants/sfl-portal/delivery/api/exceldownload", method: "POST", body: { createdAtFrom: from, createdAtTo: to } }
      ];
  const errors = [];
  for (const c of candidates) {
    try {
      const resp = await fetch(c.url, {
        method: c.method || "GET",
        credentials: "include",
        headers: c.body ? { "content-type": "application/json" } : undefined,
        body: c.body ? JSON.stringify(c.body) : undefined
      });
      if (!resp.ok) { errors.push(c.url + " → HTTP " + resp.status); continue; }
      const buf = await resp.arrayBuffer();
      const head = new Uint8Array(buf.slice(0, 2));
      if (head[0] === 0x50 && head[1] === 0x4b) { /* "PK" = xlsx(zip) */
        return { ok: true, filename: market + "-orders.xlsx", base64: toBase64(buf) };
      }
      errors.push(c.url + " → 엑셀 응답 아님");
    } catch (e) { errors.push(c.url + " → " + (e && e.message ? e.message : e)); }
  }
  return {
    ok: false,
    error: market + " 주문 엑셀 자동 다운로드에 실패했습니다. 열린 판매자센터 페이지에서 로그인 상태를 확인하고, 엑셀을 직접 내려받아 앱 주문관리의 [🌐 주문 가져오기 → 엑셀 파일 선택]을 사용해 주세요. (시도: " + errors.join(" | ") + ")"
  };
}

async function collectOrdersExcel(market, auto = false) {
  const site = ORDER_PAGES[market];
  if (!site) throw new Error("지원하지 않는 마켓: " + market);
  const tabs = await chrome.tabs.query({ url: site.match });
  let tab = tabs.find((t) => t.id);
  if (!tab) {
    /* 자동수집(auto)은 이미 열린 판매자센터 탭이 있을 때만 — 매 주기마다 새 탭을 열어 방해하지 않는다. */
    if (auto) return;
    tab = await chrome.tabs.create({ url: site.open, active: true });
    await waitTabComplete(tab.id);
    await new Promise((r) => setTimeout(r, 4000)); /* SPA 초기화 여유 */
  }
  const [injection] = await chrome.scripting.executeScript({
    target: { tabId: tab.id },
    func: fetchOrdersExcelInPage,
    args: [market]
  });
  const result = injection && injection.result;
  if (!result || !result.ok) {
    throw new Error((result && result.error) || market + " 주문 데이터를 가져오지 못했습니다");
  }
  send({ type: "orders_excel", market, filename: result.filename || "orders.xlsx", data_base64: result.base64 });
}

async function handleBridgeMessage(message) {
  if (message.type !== "command") return;
  try {
    if (message.command === "collect_active_tab") {
      /* M3: 앱 주도 수집도 결과를 앱으로 되돌려 저장한다 (팝업 경로와 동일하게). */
      const collected = await collectActiveTab(message.mode || "new");
      if (collected && collected.ok && collected.product) {
        await sendCollection(collected.product);
      } else {
        throw new Error((collected && collected.error) || "현재 탭에서 상품을 수집하지 못했습니다");
      }
    }
    if (message.command === "collect_orders_excel") await collectOrdersExcel(message.market, !!message.auto);
    if (message.command === "reload_active_tab") (await activeTab()).id && chrome.tabs.reload((await activeTab()).id);
    /* 확장 자체 재로드 — collector.js 수정 후 chrome://extensions 수동 새로고침 없이 최신 코드 반영 */
    if (message.command === "reload_extension") chrome.runtime.reload();
    if (message.command === "navigate_active_tab") {
      if (!/^https?:/i.test(message.url || "")) throw new Error("http/https 주소만 이동할 수 있습니다.");
      await chrome.tabs.update((await activeTab()).id, { url: message.url });
    }
    if (message.command === "get_active_tab") {
      const tab = await activeTab();
      send({ type: "active_tab", tab: { title: tab.title || "", url: tab.url || "" } });
    }
  } catch (error) {
    send({ type: "error", message: error.message || String(error) });
  }
}

chrome.runtime.onMessage.addListener((message, sender, respond) => {
  (async () => {
    if (message.type === "collection_result") {
      await connect();
      const saved = await sendCollection(message.product);
      respond({ ok: true, master_id: saved.master_id, sku: saved.sku });
    } else if (message.type === "connect") {
      await chrome.storage.local.set({ endpoint: message.endpoint.trim(), token: message.token.trim() });
      if (socket) socket.close();
      await connect();
      respond({ ok: true });
    } else if (message.type === "collect") {
      await connect();
      const collected = await collectActiveTab(message.mode || "new");
      respond(collected);
    } else if (message.type === "save_collection") {
      await connect();
      const saved = await sendCollection(message.product);
      if (saved.type === "collection_diff") {
        /* 재수집: 앱이 변경점을 돌려줬다 — 팝업이 사용자 확인 후 confirmed로 재요청한다. */
        respond({ ok: true, diff: true, changes: saved.changes || [], sku: saved.sku });
      } else {
        respond({ ok: true, master_id: saved.master_id, sku: saved.sku });
      }
    } else if (message.type === "status") {
      respond({ ...(await config()), ...(await socketStatus()) });
    }
  })().catch((error) => respond({ ok: false, error: error.message || String(error) }));
  return true;
});

function notifyPopup() {
  chrome.runtime.sendMessage({ type: "bridge_status", connected: !!(socket && socket.readyState === WebSocket.OPEN) }).catch(() => {});
}
chrome.runtime.onStartup.addListener(() => connect().catch(() => {}));
chrome.runtime.onInstalled.addListener(() => { ensureKeepalive(); connect().catch(() => {}); });

/* MV3 서비스워커는 유휴 시 언로드되어, 앱을 재시작하면 확장이 스스로 재연결하지 못한다.
   chrome.alarms 로 주기적으로 워커를 깨워 연결이 끊겨 있으면 재연결한다 (최소 주기 30초). */
function ensureKeepalive() {
  try { chrome.alarms.create("bridge-keepalive", { periodInMinutes: 0.5 }); } catch (_) {}
}
ensureKeepalive();
if (chrome.alarms && chrome.alarms.onAlarm) {
  chrome.alarms.onAlarm.addListener((alarm) => {
    if (alarm.name !== "bridge-keepalive") return;
    if (!socket || socket.readyState !== WebSocket.OPEN) connect().catch(() => {});
  });
}
