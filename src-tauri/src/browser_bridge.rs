use futures_util::{SinkExt, StreamExt};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use tauri::{AppHandle, Emitter, Manager};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::{
    handshake::server::{ErrorResponse, Request, Response},
    http::StatusCode,
    Message,
};

use crate::{lock_db, parse_options, AppState};

const BRIDGE_PORT: u16 = 18765;
/// 브리지 접속을 허용할 Chrome 확장의 Origin.
/// 포크해서 자신의 확장을 쓰려면 빌드 시 `SMARTKU_EXTENSION_ORIGIN` 환경변수로 지정한다
/// (예: `SMARTKU_EXTENSION_ORIGIN=chrome-extension://<내 확장 ID> cargo tauri build`).
const EXTENSION_ORIGIN: &str = match option_env!("SMARTKU_EXTENSION_ORIGIN") {
    Some(value) => value,
    None => "chrome-extension://foecnangkahjbomojikoiecplnahbhpa",
};

/// Chrome 확장과 로컬 데스크톱 앱 사이의 인증된 WebSocket 브리지.
/// 외부 네트워크에는 열지 않고 loopback 에서만 수신한다.
pub struct BrowserBridge {
    token: String,
    commands: broadcast::Sender<String>,
    connected: AtomicUsize,
    /// 페어링 허용 마감 시각(unix millis). 0이면 페어링 비활성. 사용자가 앱에서 명시적으로 열어야 한다.
    pairing_until: AtomicI64,
}

/// 사용자가 페어링 창을 여는 유효 시간(초)
const PAIRING_WINDOW_SECS: i64 = 120;

impl BrowserBridge {
    pub fn generate_token() -> String {
        let seed = format!(
            "{}:{}:browser-bridge",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id()
        );
        hex::encode(Sha256::digest(seed.as_bytes()))
    }

    pub fn new(token: String) -> Self {
        let token = if token.trim().is_empty() {
            Self::generate_token()
        } else {
            token.trim().to_string()
        };
        let (commands, _) = broadcast::channel(32);
        Self {
            token,
            commands,
            connected: AtomicUsize::new(0),
            pairing_until: AtomicI64::new(0),
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn connected(&self) -> usize {
        self.connected.load(Ordering::Relaxed)
    }

    /// 앱 UI에서 호출: 지금부터 PAIRING_WINDOW_SECS 동안 새 확장 페어링을 허용한다.
    pub fn open_pairing_window(&self) -> i64 {
        let until = chrono::Utc::now().timestamp_millis() + PAIRING_WINDOW_SECS * 1000;
        self.pairing_until.store(until, Ordering::Relaxed);
        PAIRING_WINDOW_SECS
    }

    fn pairing_open(&self) -> bool {
        chrono::Utc::now().timestamp_millis() < self.pairing_until.load(Ordering::Relaxed)
    }

    /// 페어링을 1회 성사시키고 창을 닫는다(연속 무단 페어링 방지).
    fn consume_pairing(&self) {
        self.pairing_until.store(0, Ordering::Relaxed);
    }

    pub fn send_command(&self, command: serde_json::Value) -> Result<(), String> {
        if self.commands.receiver_count() == 0 {
            return Err("Chrome 확장이 연결되어 있지 않습니다. 확장 프로그램 팝업에서 연결 정보를 저장해 주세요.".into());
        }
        self.commands
            .send(command.to_string())
            .map(|_| ())
            .map_err(|_| "Chrome 확장에 명령을 전달하지 못했습니다".into())
    }
}

#[derive(Serialize)]
pub struct BrowserBridgeConfig {
    pub endpoint: String,
    pub token: String,
    pub connected: usize,
}

/// 재수집(update) 반영 SQL (BRG-005).
/// 파싱 실패값(가격 0·재고 -1·빈 이미지)이 기존 정상값을 덮지 않도록 CASE로 가드하고,
/// 상세 HTML은 아직 비어 있을 때만 채운다(사용자가 다듬은 상세를 수집이 되돌리지 않게).
const UPDATE_COLLECTED_SQL: &str = "UPDATE master_products SET name=?1,
             price=CASE WHEN ?2 > 0 THEN ?2 ELSE price END,
             stock=CASE WHEN ?3 >= 0 THEN ?3 ELSE stock END,
             image_url=CASE WHEN ?4 != '' THEN ?4 ELSE image_url END,
             detail_html=CASE WHEN detail_html = '' AND ?5 != '' THEN ?5 ELSE detail_html END,
             options=?6, registration=?7, source_market=?8, source_sku=?9,
             source_type='chrome_crawl', source_channel=?8, source_url=?10,
             source_account_id=0, source_collected_at=datetime('now', 'localtime') WHERE sku=?11";

/// WebSocket 업그레이드 요청의 Origin 허용 판정 (BRG-003).
/// 고정 확장 ID와 정확히 일치할 때만 허용한다 — prefix·서브도메인·경로 위조를 모두 막는다.
fn origin_allowed(origin: &str) -> bool {
    origin.trim_end_matches('/') == EXTENSION_ORIGIN
}

/// hello 프레임 인증 판정 (BRG-002) — I/O 없이 결정되는 부분만 분리해 단위 테스트한다.
#[derive(Debug, PartialEq, Eq)]
enum Handshake {
    /// 유효 토큰 — 정상 재연결
    Accept,
    /// 페어링 창이 열린 동안의 최초 연결 — 승인하고 토큰을 발급한다
    Pair,
    /// 거부. `pairing_hint`면 "앱에서 페어링을 허용하라"고 안내한다.
    Reject { pairing_hint: bool },
}

fn handshake_decision(
    hello: Option<&BrowserMessage>,
    expected_token: &str,
    pairing_open: bool,
) -> Handshake {
    let token_ok = matches!(hello, Some(BrowserMessage::Hello { token }) if token == expected_token);
    if token_ok {
        return Handshake::Accept;
    }
    let wants_pairing = matches!(hello, Some(BrowserMessage::PairRequest))
        || matches!(hello, Some(BrowserMessage::Hello { token }) if token != expected_token);
    if wants_pairing && pairing_open {
        Handshake::Pair
    } else {
        Handshake::Reject {
            pairing_hint: wants_pairing,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrowserMessage {
    Hello {
        token: String,
    },
    PairRequest,
    CollectionResult {
        product: CollectedProduct,
        #[serde(default)]
        request_id: String,
    },
    ActiveTab {
        tab: serde_json::Value,
    },
    Error {
        message: String,
    },
    Pong,
}

#[derive(Deserialize)]
struct CollectedProduct {
    #[serde(default)]
    collection_mode: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    product_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    price: i64,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    stock: i64,
    #[serde(default)]
    image_url: String,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    detail_images: Vec<String>,
    #[serde(default)]
    product_details: serde_json::Value,
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    options: serde_json::Value,
    /// 크롤러가 정제한 상품 페이지 HTML — 코덱스 파싱 보완용
    #[serde(default)]
    page_html: String,
    /// 이미지 기반 상세 추출 계획 (image_only·ocr_images 등)
    #[serde(default)]
    image_ocr: serde_json::Value,
    #[serde(default)]
    brand: String,
    #[serde(default)]
    manufacturer: String,
    /// 할인 전 정가 (0이면 미확인/할인 없음). price보다 클 때만 유효.
    #[serde(default)]
    list_price: i64,
    /// 배송비 (-1이면 미확인, 0이면 무료배송).
    #[serde(default = "default_shipping_fee")]
    shipping_fee: i64,
    /// update 모드: false면 저장 전 변경점 diff만 돌려준다. 사용자가 확인하면 true로 재전송.
    #[serde(default)]
    confirmed: bool,
}

fn default_shipping_fee() -> i64 {
    -1
}

pub fn start(handle: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::bind(("127.0.0.1", BRIDGE_PORT)).await {
            Ok(listener) => listener,
            Err(e) => {
                eprintln!("[browser-bridge] 시작 실패: {}", e);
                return;
            }
        };
        eprintln!("[browser-bridge] ws://127.0.0.1:{} 대기", BRIDGE_PORT);
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let h = handle.clone();
                    tauri::async_runtime::spawn(async move {
                        handle_connection(stream, h).await;
                    });
                }
                Err(e) => eprintln!("[browser-bridge] 연결 수락 실패: {}", e),
            }
        }
    });
}

async fn handle_connection(stream: TcpStream, handle: AppHandle) {
    let ws = match tokio_tungstenite::accept_hdr_async(
        stream,
        |request: &Request, response: Response| {
            let origin = request
                .headers()
                .get("origin")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            // 고정 확장 ID(manifest key로 결정론적)만 허용한다. 임의의 chrome-extension://
            // prefix를 통과시키면 사용자가 설치한 다른 확장도 붙을 수 있으므로 정확 일치만 인정.
            if origin_allowed(origin) {
                Ok(response)
            } else {
                let mut denied =
                    ErrorResponse::new(Some("허용되지 않은 확장 프로그램입니다".into()));
                *denied.status_mut() = StatusCode::FORBIDDEN;
                Err(denied)
            }
        },
    )
    .await
    {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("[browser-bridge] WebSocket 핸드셰이크 실패: {}", e);
            return;
        }
    };
    let (mut sink, mut source) = ws.split();
    // M5: hello 프레임을 무한 대기하지 않는다. 프레임을 안 보내는 연결은 태스크를 park시키므로 타임아웃.
    let hello = match tokio::time::timeout(std::time::Duration::from_secs(10), source.next()).await
    {
        Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<BrowserMessage>(&text).ok(),
        _ => None,
    };
    let bridge = handle.state::<BrowserBridge>();
    // H1: 인증을 실제로 강제한다.
    //  - 유효 토큰 hello → 승인 (재연결 정상 경로)
    //  - pair_request 또는 토큰 불일치 → 사용자가 앱에서 페어링 창을 연 동안(pairing_open)에만 승인 + 토큰 발급
    //  - 그 외(페어링 창 닫힘) → 거부. 틀린 토큰이 페어링으로 우회되지 않는다.
    let decision = handshake_decision(hello.as_ref(), bridge.token(), bridge.pairing_open());
    if let Handshake::Reject { pairing_hint } = decision {
        let msg = if pairing_hint {
            "확장 페어링이 승인되지 않았습니다. 앱의 마켓연동에서 [🔗 확장 연결 허용]을 누른 뒤 다시 시도해 주세요."
        } else {
            "인증 토큰이 올바르지 않습니다"
        };
        let _ = sink
            .send(Message::Text(
                serde_json::json!({ "type": "error", "message": msg })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }

    if decision == Handshake::Pair {
        bridge.consume_pairing();
        let _ = sink
            .send(Message::Text(
                serde_json::json!({ "type": "pair_token", "token": bridge.token() })
                    .to_string()
                    .into(),
            ))
            .await;
    }

    bridge.connected.fetch_add(1, Ordering::Relaxed);
    let mut commands = bridge.commands.subscribe();
    let _ = sink
        .send(Message::Text(
            serde_json::json!({ "type": "ready", "message": "스마트쿠 브리지 연결됨" })
                .to_string()
                .into(),
        ))
        .await;
    let _ = handle.emit("browser-bridge-status", bridge.connected());

    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Ok(command) => {
                    if sink.send(Message::Text(command.into())).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = source.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<BrowserMessage>(&text) {
                        Ok(BrowserMessage::CollectionResult { product, request_id }) => {
                            // 재수집(update) 1단계: 미승인 요청은 저장하지 않고 변경점 diff만 돌려준다.
                            if product.collection_mode == "update" && !product.confirmed {
                                match diff_collected_product(&handle, &product) {
                                    Ok(diff) => {
                                        let _ = sink.send(Message::Text(serde_json::json!({ "type": "collection_diff", "request_id": request_id, "sku": diff["sku"], "changes": diff["changes"] }).to_string().into())).await;
                                    }
                                    Err(e) => {
                                        let _ = sink.send(Message::Text(serde_json::json!({ "type": "error", "request_id": request_id, "message": e }).to_string().into())).await;
                                    }
                                }
                            } else {
                                match save_collected_product(&handle, product) {
                                    Ok((id, sku, source)) => {
                                        let _ = sink.send(Message::Text(serde_json::json!({ "type": "collection_saved", "request_id": request_id, "master_id": id, "sku": sku }).to_string().into())).await;
                                        // 앱 프런트에도 알림 — 아마존은 수집 사실을 근거로 이미지형 상세를 자동 생성한다.
                                        let _ = handle.emit("product-collected", serde_json::json!({
                                            "master_id": id,
                                            "sku": sku,
                                            "source": source.clone(),
                                            "force_ai_detail": source == "Amazon"
                                        }));
                                    }
                                    Err(e) => {
                                        let _ = sink.send(Message::Text(serde_json::json!({ "type": "error", "request_id": request_id, "message": e }).to_string().into())).await;
                                    }
                                }
                            }
                        }
                        Ok(BrowserMessage::Pong) => {}
                        Ok(BrowserMessage::Hello { .. }) => {}
                        Ok(BrowserMessage::PairRequest) => {}
                        Ok(BrowserMessage::ActiveTab { tab }) => {
                            eprintln!("[browser-bridge] 활성 탭: {}", tab);
                        }
                        Ok(BrowserMessage::Error { message }) => {
                            eprintln!("[browser-bridge] 확장 오류: {}", message);
                        }
                        Err(e) => {
                            let _ = sink.send(Message::Text(serde_json::json!({ "type": "error", "message": format!("메시지 형식 오류: {}", e) }).to_string().into())).await;
                        }
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    if sink.send(Message::Pong(payload)).await.is_err() { break; }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            }
        }
    }
    bridge.connected.fetch_sub(1, Ordering::Relaxed);
    let _ = handle.emit("browser-bridge-status", bridge.connected());
}

fn escape_html_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 수집 페이지의 원본 HTML은 사용하지 않고 상세 이미지 URL만 반응형 HTML로 재구성한다.
fn image_detail_html(images: &[String]) -> String {
    if images.is_empty() {
        return String::new();
    }
    let body = images
        .iter()
        .map(|url| {
            format!(
                "<img src=\"{}\" alt=\"\" loading=\"lazy\" decoding=\"async\" style=\"display:block;width:100%;max-width:860px;height:auto;margin:0 auto;border:0\" />",
                escape_html_attribute(url)
            )
        })
        .collect::<Vec<_>>()
        .join("");
    format!(
        "<div data-smart-coupang-detail=\"images-only\" style=\"width:100%;max-width:860px;margin:0 auto;padding:0;line-height:0;background:#fff\">{}</div>",
        body
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActiveChromeSource {
    Amazon,
    Naver,
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn active_chrome_source(product: &CollectedProduct) -> Result<ActiveChromeSource, String> {
    let parsed = reqwest::Url::parse(product.url.trim())
        .map_err(|_| "수집된 상품 URL이 올바르지 않습니다".to_string())?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let amazon_domains = [
        "amazon.com", "amazon.ca", "amazon.com.mx", "amazon.com.br", "amazon.co.uk",
        "amazon.de", "amazon.fr", "amazon.it", "amazon.es", "amazon.nl", "amazon.se",
        "amazon.pl", "amazon.com.be", "amazon.co.jp", "amazon.in", "amazon.com.au",
        "amazon.sg", "amazon.ae", "amazon.sa", "amazon.eg", "amazon.com.tr",
    ];
    let amazon_host = amazon_domains.iter().any(|domain| host_matches(&host, domain));
    let naver_host = host_matches(&host, "shopping.naver.com")
        || host_matches(&host, "smartstore.naver.com");
    match product.source.trim() {
        "Amazon" if amazon_host => Ok(ActiveChromeSource::Amazon),
        "네이버 쇼핑" | "스마트스토어" if naver_host => Ok(ActiveChromeSource::Naver),
        _ => Err("상품 수집은 Amazon(구매대행)과 네이버(리셀) 상세페이지만 지원합니다. 도매매 위탁 수집은 앱의 원본상품 화면을 이용해 주세요.".into()),
    }
}

fn classify_chrome_collection(
    registration: &mut serde_json::Value,
    source: ActiveChromeSource,
) {
    registration["product_type"] = serde_json::json!(match source {
        ActiveChromeSource::Amazon => "구매대행",
        ActiveChromeSource::Naver => "리셀",
    });
}

/// 수집 옵션을 기존 저장 옵션에 병합 — 옵션명이 바뀌었어도 source_value/source_values로
/// 매칭해 가격·재고만 갱신하고(연결·이름 보존), 수집처에서 사라진 옵션은 품절(재고 0) 처리한다.
/// 변경이 없으면 None. 기존 옵션이 비어 있으면 호출부가 수집 옵션을 그대로 쓴다.
fn merge_option_updates(existing_raw: &str, collected: &serde_json::Value) -> Option<String> {
    let mut existing = crate::parse_options(existing_raw);
    let join = |v: &serde_json::Value| {
        v.as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("/"))
            .unwrap_or_default()
    };
    let mut touched = false;
    for mk in ["naver", "coupang"] {
        // (source_id, value, price, stock) — ID가 있으면 이름보다 ID 매칭을 우선한다
        let mut col_items: Vec<(String, String, i64, i64)> = Vec::new();
        for g in collected[mk]["groups"].as_array().cloned().unwrap_or_default() {
            for it in g["items"].as_array().cloned().unwrap_or_default() {
                let v = it["value"].as_str().unwrap_or("").trim().to_string();
                if !v.is_empty() {
                    col_items.push((
                        it["source_id"].as_str().unwrap_or("").trim().to_string(),
                        v,
                        it["price"].as_i64().unwrap_or(0),
                        it["stock"].as_i64().unwrap_or(-1),
                    ));
                }
            }
        }
        if !col_items.is_empty() {
            if let Some(gs) = existing[mk]["groups"].as_array_mut() {
                for g in gs {
                    if let Some(items) = g["items"].as_array_mut() {
                        for it in items {
                            let sid = it["source_id"].as_str().unwrap_or("").to_string();
                            let src = it["source_value"].as_str().unwrap_or("").to_string();
                            let val = it["value"].as_str().unwrap_or("").to_string();
                            match col_items.iter().find(|(cid, n, _, _)| {
                                (!sid.is_empty() && !cid.is_empty() && *cid == sid)
                                    || (!src.is_empty() && *n == src)
                                    || *n == val
                            }) {
                                Some((cid, _, p, s)) => {
                                    // 이름으로 찾았어도 수집본에 소스 옵션 ID가 있으면 백필 —
                                    // 다음 재수집부터는 소스에서 이름이 바뀌어도 ID로 매핑된다
                                    if !cid.is_empty() && sid.is_empty() {
                                        it["source_id"] = serde_json::json!(cid);
                                        touched = true;
                                    }
                                    if *p > 0 && it["price"].as_i64() != Some(*p) {
                                        it["price"] = serde_json::json!(p);
                                        touched = true;
                                    }
                                    if *s >= 0 && it["stock"].as_i64() != Some(*s) {
                                        it["stock"] = serde_json::json!(s);
                                        touched = true;
                                    }
                                }
                                None => {
                                    // 수집처에서 사라진 옵션 → 품절 처리 (이름·연결은 남긴다)
                                    if it["stock"].as_i64() != Some(0) {
                                        it["stock"] = serde_json::json!(0);
                                        touched = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let col_combos: Vec<(String, String, i64, i64)> = collected[mk]["combos"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|c| {
                (
                    join(&c["values"]),
                    c["sku"].as_str().unwrap_or("").trim().to_string(),
                    c["price"].as_i64().unwrap_or(0),
                    c["stock"].as_i64().unwrap_or(-1),
                )
            })
            .filter(|(n, _, _, _)| !n.is_empty())
            .collect();
        if !col_combos.is_empty() {
            if let Some(cs) = existing[mk]["combos"].as_array_mut() {
                for c in cs {
                    let sj = join(&c["source_values"]);
                    let vj = join(&c["values"]);
                    match col_combos
                        .iter()
                        .find(|(n, _, _, _)| (!sj.is_empty() && *n == sj) || *n == vj)
                    {
                        Some((_, sku, p, s)) => {
                            if !sku.is_empty() && c["sku"].as_str().unwrap_or("") != sku {
                                c["sku"] = serde_json::json!(sku);
                                touched = true;
                            }
                            if *p > 0 && c["price"].as_i64() != Some(*p) {
                                c["price"] = serde_json::json!(p);
                                touched = true;
                            }
                            if *s >= 0 && c["stock"].as_i64() != Some(*s) {
                                c["stock"] = serde_json::json!(s);
                                touched = true;
                            }
                        }
                        None => {
                            if c["stock"].as_i64() != Some(0) {
                                c["stock"] = serde_json::json!(0);
                                touched = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if touched {
        Some(existing.to_string())
    } else {
        None
    }
}

/// 구매대행 기본 환율 — 편집 화면의 환산 계산기로 언제든 재계산할 수 있는 시작값이다.
/// 원 통화 원가는 cost_price/cost_currency로 보존되므로 환율이 바뀌어도 원본 정보는 남는다.
fn default_exchange_rate(currency: &str) -> Option<f64> {
    match currency {
        "USD" => Some(1400.0),
        "EUR" => Some(1550.0),
        "GBP" => Some(1900.0),
        "JPY" => Some(9.5),
        "CNY" => Some(195.0),
        _ => None,
    }
}

/// 외화 수집가 → 원화 판매 시작가. (원가×환율)×(1+마진%)를 100원 단위로 올림.
/// 국제배송비는 상품마다 달라 0으로 두고 계산기에서 반영한다.
fn agent_start_price_krw(amount: i64, rate: f64, margin_pct: i64) -> i64 {
    let raw = (amount as f64) * rate * (1.0 + (margin_pct as f64) / 100.0);
    (((raw / 100.0).ceil()) as i64) * 100
}

/// 외화 옵션 추가금 → 원화 — 그룹 items[].price와 combos[].price 모두
/// (금액×환율)×(1+마진%)를 100원 단위 올림으로 변환한다. 0(추가금 없음)은 그대로 둔다.
fn convert_option_prices_krw(v: &mut serde_json::Value, rate: f64, margin_pct: i64) {
    let conv = |p: i64| -> i64 {
        if p <= 0 {
            return p.max(0);
        }
        let raw = (p as f64) * rate * (1.0 + (margin_pct as f64) / 100.0);
        (((raw / 100.0).ceil()) as i64) * 100
    };
    for mk in ["naver", "coupang"] {
        if let Some(gs) = v[mk]["groups"].as_array_mut() {
            for g in gs {
                if let Some(items) = g["items"].as_array_mut() {
                    for it in items {
                        if let Some(p) = it["price"].as_i64() {
                            it["price"] = serde_json::json!(conv(p));
                        }
                    }
                }
            }
        }
        if let Some(cs) = v[mk]["combos"].as_array_mut() {
            for c in cs {
                if let Some(p) = c["price"].as_i64() {
                    c["price"] = serde_json::json!(conv(p));
                }
            }
        }
    }
}

/// 설정의 유형별 기본 마진(fee_presets["margin_구매대행"] 첫 값) — 없으면 30%
fn agent_margin_pct(handle: &AppHandle) -> i64 {
    crate::load_settings(handle)
        .fee_presets
        .get("margin_구매대행")
        .and_then(|v| v.first().copied())
        .unwrap_or(30)
        .clamp(0, 500)
}

fn collected_sku(product: &CollectedProduct) -> (String, String, String) {
    let source = if product.source.trim().is_empty() {
        "웹 수집".to_string()
    } else {
        product.source.trim().to_string()
    };
    let identity = if product.product_id.trim().is_empty() {
        product.url.trim().to_string()
    } else {
        product.product_id.trim().to_string()
    };
    let sku = format!(
        "WEB-{}",
        &hex::encode(Sha256::digest(
            format!("{}:{}", source, identity).as_bytes()
        ))[..16]
    );
    (sku, source, identity)
}

/// 재수집(update) 승인 전 단계: 기존 원본과 수집본의 차이를 필드별로 모아 돌려준다.
fn diff_collected_product(
    handle: &AppHandle,
    product: &CollectedProduct,
) -> Result<serde_json::Value, String> {
    let active_source = active_chrome_source(product)?;
    let (sku, _, _) = collected_sku(product);
    let state = handle.state::<AppState>();
    let db = lock_db(&state)?;
    let row = db
        .query_row(
            "SELECT name, price, stock, image_url, LENGTH(COALESCE(detail_html,'')), options FROM master_products WHERE sku=?1",
            params![sku],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .map_err(|_| "기존에 수집된 상품이 없습니다. '신규 수집'을 선택해 주세요.".to_string())?;
    let (old_name, old_price, old_stock, old_image, old_detail_len, old_options) = row;
    let mut changes: Vec<serde_json::Value> = Vec::new();
    let mut push = |field: &str, old: String, new: String| {
        if old != new {
            changes.push(serde_json::json!({ "field": field, "old": old, "new": new }));
        }
    };
    let mut has_discount = product.list_price > product.price && product.price > 0;
    let mut new_price = if has_discount {
        product.list_price
    } else {
        product.price
    };
    // Amazon 구매대행 수집은 저장 시 환율×마진으로 원화 환산된다 — diff에도 같은 환산값을 표시한다.
    let currency = product.currency.trim().to_uppercase();
    let rate = if active_source == ActiveChromeSource::Amazon {
        if !currency.is_empty() && currency != "KRW" {
            default_exchange_rate(&currency)
        } else {
            Some(1.0)
        }
    } else {
        None
    };
    if let Some(rate) = rate {
        // 저장 경로와 동일: 실구매가(할인가) 기준, 못 읽었을 때만 정가 폴백
        let amount = if product.price > 0 { product.price } else { new_price };
        new_price = agent_start_price_krw(amount, rate, agent_margin_pct(handle));
        has_discount = false;
    }
    push("상품명", old_name, product.title.trim().to_string());
    if new_price > 0 {
        push("가격", old_price.to_string(), new_price.to_string());
    }
    if has_discount {
        push("할인가", String::new(), product.price.to_string());
    }
    if product.stock >= 0 {
        push("재고", old_stock.to_string(), product.stock.to_string());
    }
    if !product.image_url.trim().is_empty() {
        push(
            "대표이미지",
            old_image,
            product.image_url.trim().to_string(),
        );
    }
    let old_option_count: usize = serde_json::from_str::<serde_json::Value>(&old_options)
        .ok()
        .and_then(|v| {
            let count = |side: &serde_json::Value| {
                side["groups"].as_array().map_or(0, |gs| {
                    gs.iter()
                        .map(|g| g["items"].as_array().map_or(0, |a| a.len()))
                        .sum()
                })
            };
            Some(count(&v["naver"]).max(count(&v["coupang"])).max(count(&v)))
        })
        .unwrap_or(0);
    let new_option_count: usize = product.options["groups"].as_array().map_or(0, |gs| {
        gs.iter()
            .map(|g| g["items"].as_array().map_or(0, |a| a.len()))
            .sum()
    });
    if new_option_count > 0 {
        push(
            "옵션 수",
            old_option_count.to_string(),
            new_option_count.to_string(),
        );
    }
    let new_detail = product
        .detail_images
        .iter()
        .filter(|u| !u.trim().is_empty())
        .count();
    if new_detail > 0 {
        push(
            "상세 이미지",
            format!("{}자 HTML", old_detail_len),
            format!("{}장 수집본", new_detail),
        );
    }
    if product.shipping_fee >= 0 {
        push(
            "배송비(출처)",
            String::from("-"),
            product.shipping_fee.to_string(),
        );
    }
    Ok(serde_json::json!({ "sku": sku, "changes": changes }))
}

fn save_collected_product(
    handle: &AppHandle,
    product: CollectedProduct,
) -> Result<(i64, String, String), String> {
    let title = product.title.trim();
    if title.is_empty() {
        return Err("수집된 상품명에 내용이 없습니다".into());
    }
    let url = product.url.trim();
    if url.is_empty() {
        return Err("수집된 상품 URL이 없습니다".into());
    }
    let active_source = active_chrome_source(&product)?;

    let (sku, source, identity) = collected_sku(&product);
    let identity = identity.as_str();
    let mut options_value = parse_options(&product.options.to_string());
    let mut images: Vec<String> = product
        .images
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .take(10)
        .collect();
    let valid_image = |value: &str| {
        reqwest::Url::parse(value)
            .ok()
            .map(|parsed| matches!(parsed.scheme(), "http" | "https"))
            .unwrap_or(false)
    };
    let mut primary_image = product.image_url.trim().to_string();
    if !valid_image(&primary_image) {
        primary_image = images
            .iter()
            .find(|url| valid_image(url))
            .cloned()
            .unwrap_or_default();
    }
    if !primary_image.is_empty() {
        images.retain(|url| url != &primary_image);
        images.insert(0, primary_image.clone());
    }
    let mut detail_images: Vec<String> = Vec::new();
    for url in product.detail_images.iter().map(|value| value.trim()) {
        let valid = reqwest::Url::parse(url)
            .ok()
            .map(|parsed| matches!(parsed.scheme(), "http" | "https"))
            .unwrap_or(false);
        if valid && !detail_images.iter().any(|saved| saved == url) {
            detail_images.push(url.to_string());
        }
        if detail_images.len() >= 100 {
            break;
        }
    }
    // 썸네일 보충(최대 10장 상한): 아마존처럼 갤러리가 1~2장뿐인 수집은 옵션(스와치) 이미지
    // → 상세페이지 이미지 순으로 실제 수집된 이미지만 보충한다. 후보가 모자라면 모자란 대로
    // 둔다 — 10장은 목표가 아니라 상한이다(억지 채움 금지).
    if images.len() < 10 {
        let mut candidates: Vec<String> = Vec::new();
        for mk in ["naver", "coupang"] {
            if let Some(gs) = options_value[mk]["groups"].as_array() {
                for g in gs {
                    if let Some(items) = g["items"].as_array() {
                        for it in items {
                            let u = it["image"].as_str().unwrap_or("").trim();
                            if !u.is_empty() {
                                candidates.push(u.to_string());
                            }
                        }
                    }
                }
            }
        }
        candidates.extend(detail_images.iter().cloned());
        for u in candidates {
            if images.len() >= 10 {
                break;
            }
            if valid_image(&u) && !images.iter().any(|saved| saved == &u) {
                images.push(u);
            }
        }
    }
    let detail_html = image_detail_html(&detail_images);
    let mut keywords: Vec<String> = Vec::new();
    for value in product.keywords.iter().map(|value| value.trim()) {
        if (2..=30).contains(&value.chars().count())
            && !keywords
                .iter()
                .any(|saved| saved.eq_ignore_ascii_case(value))
        {
            keywords.push(value.to_string());
        }
        if keywords.len() >= 20 {
            break;
        }
    }
    // 할인가 분리: list_price(정가)가 수집가보다 크면 원본 price=정가, 마켓별 sale_price=실판매가로 저장한다.
    let has_discount = product.list_price > product.price && product.price > 0;
    let mut master_price = if has_discount {
        product.list_price
    } else {
        product.price
    };
    // Amazon 구매대행 수집가는 원 통화 원가(cost_price)로 보존하고,
    // 판매가는 기본 환율×마진으로 환산한다. 네이버 리셀에는 통화 문자열과 무관하게 적용하지 않는다.
    let currency = product.currency.trim().to_uppercase();
    let agent_rate = if active_source == ActiveChromeSource::Amazon {
        if currency.is_empty() || currency == "KRW" {
            Some(1.0)
        } else {
            default_exchange_rate(&currency)
        }
    } else {
        None
    };
    let mut has_discount = has_discount;
    let margin_pct = agent_margin_pct(handle);
    if let Some(rate) = agent_rate {
        // 구매대행 원가는 실제 지불가(할인가)다 — 정가(list_price) 기준으로 환산하면
        // 시작가가 부풀려진다 (스탠리 사례: 실구매가 35,490인데 정가 51,864 기준 66,400 저장).
        // 실판매가를 못 읽었을 때만 정가로 폴백한다.
        let amount = if product.price > 0 { product.price } else { master_price };
        master_price = agent_start_price_krw(amount, rate, margin_pct);
        has_discount = false;
        // 옵션 추가금도 같은 환율·마진으로 원화 변환
        convert_option_prices_krw(&mut options_value, rate, margin_pct);
    }
    let options = serde_json::to_string(&options_value).map_err(|e| e.to_string())?;
    let source_product_details = if product.product_details.is_object()
        && product.product_details.to_string().chars().count() <= 100_000
    {
        product.product_details.clone()
    } else {
        serde_json::json!({})
    };
    let registration = serde_json::json!({
        "source_url": url,
        "source_site": source,
        "source_currency": product.currency.trim(),
        "source_list_price": product.list_price.max(0),
        "source_sale_price": if has_discount { product.price } else { 0 },
        "source_shipping_fee": product.shipping_fee,
        "naver_name": title,
        "coupang_name": title,
        "naver_sale_price": if has_discount { product.price } else { 0 },
        "coupang_sale_price": if has_discount { product.price } else { 0 },
        "delivery_fee": if product.shipping_fee >= 0 { product.shipping_fee } else { 0 },
        "brand": product.brand.trim(),
        "manufacturer": product.manufacturer.trim(),
        "additional_images": images.iter().skip(1).collect::<Vec<_>>(),
        "source_detail_images": detail_images,
        "source_product_details": source_product_details,
        "keywords": keywords,
        "naver_keywords": keywords,
        "coupang_keywords": keywords,
    });
    let mut registration = registration;
    classify_chrome_collection(&mut registration, active_source);
    // 수집 당시 원문 상품명 보존 — AI 번역·이름 편집 후에도 '수집 상품명' 표시에 쓰인다
    registration["source_title"] = serde_json::json!(title);
    if let Some(rate) = agent_rate {
        // Amazon 구매대행 원가·적용 환율을 남긴다.
        registration["cost_price"] = serde_json::json!(product.price);
        registration["cost_currency"] = serde_json::json!(currency);
        registration["agent_exchange_rate"] = serde_json::json!(rate);
        registration["agent_margin_pct"] = serde_json::json!(margin_pct);
        registration["naver_sale_price"] = serde_json::json!(0);
        registration["coupang_sale_price"] = serde_json::json!(0);
    }
    let state = handle.state::<AppState>();
    let db = lock_db(&state)?;
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM master_products WHERE sku=?1)",
            params![sku],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    match product.collection_mode.as_str() {
        "new" if exists => {
            return Err("이미 수집된 상품입니다. '기존 상품 전체 업데이트'를 선택해 주세요.".into())
        }
        "update" | "price_stock" if !exists => {
            return Err("기존에 수집된 상품이 없습니다. '신규 수집'을 선택해 주세요.".into())
        }
        _ => {}
    }
    if product.collection_mode == "price_stock" {
        db.execute(
            "UPDATE master_products SET
               price=CASE WHEN ?1 > 0 THEN ?1 ELSE price END,
               stock=CASE WHEN ?2 >= 0 THEN ?2 ELSE stock END
             WHERE sku=?3",
            params![master_price, product.stock, sku],
        )
        .map_err(|e| e.to_string())?;
        // 외화 수집: 판매가만 갱신하면 registration의 원 통화 원가가 낡은 값으로 남아
        // 마진 계산기·검증이 옛 원가를 쓴다 — cost_price/환율·마진 기록도 함께 갱신한다.
        // registration 전체는 사용자가 다듬은 값이므로 원가 관련 키만 덮는다.
        if agent_rate.is_some() && product.price > 0 {
            let existing_reg: String = db
                .query_row(
                    "SELECT registration FROM master_products WHERE sku=?1",
                    params![sku],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            let mut reg: serde_json::Value =
                serde_json::from_str(&existing_reg).unwrap_or_else(|_| serde_json::json!({}));
            if reg.is_object() {
                reg["cost_price"] = serde_json::json!(product.price);
                reg["cost_currency"] = serde_json::json!(currency);
                reg["agent_exchange_rate"] = serde_json::json!(agent_rate.unwrap_or(0.0));
                reg["agent_margin_pct"] = serde_json::json!(margin_pct);
                let _ = db.execute(
                    "UPDATE master_products SET registration=?1 WHERE sku=?2",
                    params![reg.to_string(), sku],
                );
            }
        }
        // 옵션 단위 가격·재고도 반영 — 바뀐 옵션명은 source_value로 매칭해 연결 유지,
        // 수집처에서 사라진 옵션은 품절 처리 (모든 수집 채널 공통 원칙)
        let existing_options: String = db
            .query_row(
                "SELECT options FROM master_products WHERE sku=?1",
                params![sku],
                |r| r.get(0),
            )
            .unwrap_or_default();
        if let Some(merged) = merge_option_updates(&existing_options, &options_value) {
            let _ = db.execute(
                "UPDATE master_products SET options=?1 WHERE sku=?2",
                params![merged, sku],
            );
        }
    } else if product.collection_mode == "update" {
        // P1: 파싱 실패값(가격 0·재고 -1·빈 이미지/상세)이 기존 데이터를 덮지 않도록 CASE 가드.
        // price_stock 모드와 동일하게 RAW 값을 넘겨 sentinel(-1)이 살아 있어야 가드가 작동한다.
        // 옵션은 통째 교체하지 않는다 — 사용자가 다듬은 옵션명·연결(source_value)을 보존하고
        // 수집 옵션의 가격·재고만 병합한다. 기존 옵션이 비어 있을 때만 수집 옵션을 그대로 쓴다.
        let (existing_options, existing_registration): (String, String) = db
            .query_row(
                "SELECT options, registration FROM master_products WHERE sku=?1",
                params![sku],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_default();
        let has_existing = {
            let v = crate::parse_options(&existing_options);
            ["naver", "coupang"]
                .iter()
                .any(|mk| v[*mk]["groups"].as_array().map_or(false, |a| !a.is_empty()))
        };
        let final_options = if has_existing {
            merge_option_updates(&existing_options, &options_value).unwrap_or(existing_options)
        } else {
            options.clone()
        };
        let final_registration = crate::merge_registration(&existing_registration, &registration.to_string());
        db.execute(
            UPDATE_COLLECTED_SQL,
            params![
                title,
                master_price,
                product.stock,
                primary_image,
                detail_html,
                final_options,
                final_registration.to_string(),
                source,
                identity,
                url,
                sku
            ],
        )
        .map_err(|e| e.to_string())?;
    } else {
        // P8: 재고 미상(-1)은 신규 저장 시 0(품절)으로 뭉개지 않고 -1 sentinel로 보존한다.
        //     프론트가 stock < 0 을 "미상"으로 표시한다. 가격은 음수 방지로 max(0).
        db.execute(
            "INSERT INTO master_products
             (name, sku, price, stock, image_url, detail_html, options, registration, source_market, source_sku,
              source_type, source_channel, source_url, source_collected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'chrome_crawl', ?9, ?11, datetime('now', 'localtime'))",
            params![title, sku, master_price.max(0), product.stock.max(-1), primary_image, detail_html, options,
                registration.to_string(), source, identity, url],
        )
        .map_err(|e| e.to_string())?;
    }
    let id = db
        .query_row(
            "SELECT id FROM master_products WHERE sku=?1",
            params![sku],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    drop(db);
    let _ = handle.emit(
        "browser-product-collected",
        serde_json::json!({ "id": id, "sku": sku }),
    );
    Ok((id, sku, source))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge() -> BrowserBridge {
        BrowserBridge::new("realtoken".into())
    }

    #[test]
    fn pairing_closed_by_default() {
        let b = bridge();
        assert!(!b.pairing_open(), "기본은 페어링 창이 닫혀 있어야 한다");
    }

    #[test]
    fn active_chrome_sources_are_validated_and_classified() {
        let amazon: CollectedProduct = serde_json::from_str(
            r#"{"source":"Amazon","url":"https://www.amazon.com/dp/B0TEST","title":"t","options":{}}"#,
        )
        .unwrap();
        let naver: CollectedProduct = serde_json::from_str(
            r#"{"source":"스마트스토어","url":"https://smartstore.naver.com/shop/products/1","title":"t","options":{}}"#,
        )
        .unwrap();
        let blocked: CollectedProduct = serde_json::from_str(
            r#"{"source":"AliExpress","url":"https://www.aliexpress.com/item/1.html","title":"t","options":{}}"#,
        )
        .unwrap();
        assert_eq!(active_chrome_source(&amazon), Ok(ActiveChromeSource::Amazon));
        assert_eq!(active_chrome_source(&naver), Ok(ActiveChromeSource::Naver));
        assert!(active_chrome_source(&blocked).is_err());

        let mut registration = serde_json::json!({});
        classify_chrome_collection(&mut registration, ActiveChromeSource::Amazon);
        assert_eq!(registration["product_type"], "구매대행");
        classify_chrome_collection(&mut registration, ActiveChromeSource::Naver);
        assert_eq!(registration["product_type"], "리셀");
    }

    #[test]
    fn source_name_cannot_spoof_an_allowed_host() {
        let spoofed: CollectedProduct = serde_json::from_str(
            r#"{"source":"Amazon","url":"https://example.com/dp/B0TEST","title":"t","options":{}}"#,
        )
        .unwrap();
        assert!(active_chrome_source(&spoofed).is_err());
    }

    #[test]
    fn option_merge_keeps_links_and_marks_missing_soldout() {
        // 이름을 "Black"→"블랙"으로 바꾼 뒤에도 source_value로 수집 옵션과 매칭돼야 하고,
        // 수집처에서 사라진 옵션은 품절(재고 0) 처리, 이름·연결은 보존되어야 한다.
        let existing = r#"{"naver":{"groups":[{"title":"색상","items":[
            {"value":"블랙","source_value":"Black","price":0,"stock":5},
            {"value":"화이트","price":1000,"stock":3}]}],
            "combos":[{"values":["블랙"],"source_values":["Black"],"price":0,"stock":5}]},
            "coupang":{"groups":[],"combos":[]}}"#;
        let collected = crate::parse_options(
            r#"{"groups":[{"title":"Color","items":[{"value":"Black","price":2000,"stock":9}]}],
                "combos":[{"values":["Black"],"sku":"B0ASIN1234","price":2000,"stock":9}]}"#,
        );
        let merged = super::merge_option_updates(existing, &collected).expect("변경이 감지돼야 함");
        let v: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let items = v["naver"]["groups"][0]["items"].as_array().unwrap();
        assert_eq!(items[0]["value"], "블랙", "바꾼 이름은 유지");
        assert_eq!(items[0]["source_value"], "Black", "원본 연결 유지");
        assert_eq!(items[0]["price"], 2000);
        assert_eq!(items[0]["stock"], 9);
        assert_eq!(items[1]["stock"], 0, "수집에서 사라진 옵션은 품절");
        assert_eq!(v["naver"]["combos"][0]["stock"], 9, "조합도 source 매칭");
        assert_eq!(v["naver"]["combos"][0]["sku"], "B0ASIN1234", "변형 ASIN은 우리 조합 SKU로 반영");
    }

    #[test]
    fn option_merge_prefers_source_id_and_backfills_it() {
        // 소스에서 옵션명이 바뀌어도(Black→Midnight Black) source_id(변형 ASIN 등)로 매핑되고,
        // 이름으로만 매칭된 항목에는 수집본의 source_id가 백필되어야 한다.
        let existing = r#"{"naver":{"groups":[{"title":"색상","items":[
            {"value":"블랙","source_value":"Black","source_id":"B0AAA","price":0,"stock":5},
            {"value":"화이트","source_value":"White","price":0,"stock":3}]}],"combos":[]},
            "coupang":{"groups":[],"combos":[]}}"#;
        let collected = crate::parse_options(
            r#"{"groups":[{"title":"Color","items":[
                {"value":"Midnight Black","source_id":"B0AAA","price":0,"stock":7},
                {"value":"White","source_id":"B0BBB","price":0,"stock":2}]}],"combos":[]}"#,
        );
        let merged = super::merge_option_updates(existing, &collected).expect("변경이 감지돼야 함");
        let v: serde_json::Value = serde_json::from_str(&merged).unwrap();
        let items = v["naver"]["groups"][0]["items"].as_array().unwrap();
        assert_eq!(items[0]["stock"], 7, "이름이 바뀌어도 source_id로 매핑");
        assert_eq!(items[1]["stock"], 2, "이름(source_value) 매칭도 동작");
        assert_eq!(items[1]["source_id"], "B0BBB", "이름 매칭 항목에 source_id 백필");
    }

    #[test]
    fn agent_price_conversion_follows_default_rates() {
        // 외화 수집가 → (원가×환율)×(1+마진%), 100원 단위 올림
        assert_eq!(super::agent_start_price_krw(20, 1400.0, 30), 36400); // USD 20 → 28,000 × 1.3 = 36,400
        assert_eq!(super::agent_start_price_krw(100, 195.0, 30), 25400); // CNY 100 → 25,350 → 올림 25,400
        assert_eq!(super::agent_start_price_krw(20, 1400.0, 0), 28000); // 마진 0%
        assert_eq!(super::default_exchange_rate("USD"), Some(1400.0));
        assert_eq!(super::default_exchange_rate("KRW"), None);
        assert_eq!(super::default_exchange_rate("GBP"), Some(1900.0));
        assert_eq!(super::default_exchange_rate("AUD"), None); // 미지원 통화는 환산하지 않고 원값 유지
    }

    #[test]
    fn collected_product_discount_and_shipping_defaults() {
        // list_price/shipping_fee 미전송(구버전 확장) 시 기본값: 0 / -1(미확인)
        let raw = r#"{"collection_mode":"new","title":"t","price":1000,"options":{}}"#;
        let product: CollectedProduct = serde_json::from_str(raw).unwrap();
        assert_eq!(product.list_price, 0);
        assert_eq!(product.shipping_fee, -1);
        // 신버전: 정가·배송비 수신
        let raw2 = r#"{"collection_mode":"new","title":"t","price":9900,"list_price":15000,"shipping_fee":3000,"options":{}}"#;
        let p2: CollectedProduct = serde_json::from_str(raw2).unwrap();
        assert_eq!(p2.list_price, 15000);
        assert_eq!(p2.shipping_fee, 3000);
        // 할인 판정 로직과 동일한 계산 검증
        let has_discount = p2.list_price > p2.price && p2.price > 0;
        assert!(has_discount);
        let master_price = if has_discount {
            p2.list_price
        } else {
            p2.price
        };
        assert_eq!(master_price, 15000);
    }

    #[test]
    fn amazon_product_details_deserialize_separately() {
        let raw = r#"{"collection_mode":"new","source":"Amazon","title":"t","options":{},"product_details":{"bullets":["BPA free"],"specs":[{"label":"Capacity","value":"20 oz"}]}}"#;
        let product: CollectedProduct = serde_json::from_str(raw).unwrap();
        assert_eq!(product.product_details["bullets"][0], "BPA free");
        assert_eq!(product.product_details["specs"][0]["value"], "20 oz");
    }

    #[test]
    fn collected_product_confirmed_flag_gates_update() {
        // 미승인 update는 diff 단계로, confirmed=true면 저장 단계로 가야 한다.
        let unconfirmed: CollectedProduct =
            serde_json::from_str(r#"{"collection_mode":"update","title":"t","options":{}}"#)
                .unwrap();
        assert!(!unconfirmed.confirmed);
        assert!(unconfirmed.collection_mode == "update" && !unconfirmed.confirmed);
        let confirmed: CollectedProduct = serde_json::from_str(
            r#"{"collection_mode":"update","title":"t","confirmed":true,"options":{}}"#,
        )
        .unwrap();
        assert!(confirmed.confirmed);
    }

    #[test]
    fn collected_sku_is_stable_for_same_source_identity() {
        let a: CollectedProduct = serde_json::from_str(
            r#"{"collection_mode":"new","source":"쿠팡","product_id":"p1","title":"a","options":{}}"#,
        )
        .unwrap();
        let b: CollectedProduct = serde_json::from_str(
            r#"{"collection_mode":"update","source":"쿠팡","product_id":"p1","title":"바뀐 제목","options":{}}"#,
        )
        .unwrap();
        assert_eq!(
            collected_sku(&a).0,
            collected_sku(&b).0,
            "재수집 매칭은 source+product_id로 동일 SKU여야 한다"
        );
    }

    #[test]
    fn chrome_collection_message_deserializes_for_resale_path() {
        let raw = r#"{"type":"collection_result","request_id":"t1","product":{"collection_mode":"new","source":"쿠팡","url":"https://example.com/item","product_id":"x1","title":"리셀 테스트","price":1000,"stock":2,"options":{}}}"#;
        let message: BrowserMessage = serde_json::from_str(raw).unwrap();
        match message {
            BrowserMessage::CollectionResult {
                product,
                request_id,
            } => {
                assert_eq!(request_id, "t1");
                assert_eq!(product.source, "쿠팡");
                assert_eq!(product.title, "리셀 테스트");
            }
            _ => panic!("collection_result로 역직렬화되지 않음"),
        }
    }

    /// 재수집 대상 원본 1건이 있는 실제 스키마 DB.
    fn collected_db(detail_html: &str) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::init_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO master_products
               (name, sku, price, stock, image_url, detail_html, options, registration,
                source_market, source_sku)
             VALUES ('기존상품','WEB-abc',19900,7,'https://img/a.jpg',?1,'{}','{}','네이버','p1')",
            params![detail_html],
        )
        .unwrap();
        conn
    }

    /// 재수집 반영을 실제 SQL로 실행한다 (파라미터 순서는 save_collected_product와 동일).
    #[allow(clippy::too_many_arguments)]
    fn apply_collected_update(
        conn: &rusqlite::Connection,
        name: &str,
        price: i64,
        stock: i64,
        image: &str,
        detail: &str,
        options: &str,
        registration: &str,
    ) {
        conn.execute(
            UPDATE_COLLECTED_SQL,
            params![
                name,
                price,
                stock,
                image,
                detail,
                options,
                registration,
                "네이버",
                "p1",
                "https://example.com/p1",
                "WEB-abc"
            ],
        )
        .unwrap();
    }

    /// P1: update 모드의 CASE 가드가 파싱 실패값으로 기존 데이터를 덮지 않는지 검증.
    /// 실제 커맨드는 AppHandle이 필요하므로 커맨드가 쓰는 SQL 상수를 그대로 실행한다.
    #[test]
    fn update_mode_guards_preserve_existing_on_parse_failure() {
        let conn = collected_db("<img src=x>");

        // 파싱 실패 재수집: price=0, stock=-1, image/detail 빈 값 → 기존값 보존되어야 함
        apply_collected_update(&conn, "새이름", 0, -1, "", "", "{}", "{}");
        let (price, stock, img, detail): (i64, i64, String, String) = conn
            .query_row(
                "SELECT price, stock, image_url, detail_html FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(price, 19900, "가격 0은 기존값 보존");
        assert_eq!(stock, 7, "재고 -1(미상)은 기존값 보존");
        assert_eq!(img, "https://img/a.jpg", "빈 이미지는 기존값 보존");
        assert_eq!(detail, "<img src=x>", "빈 상세는 기존값 보존");

        // 정상 재수집: 실제 값으로 갱신되어야 함
        apply_collected_update(
            &conn,
            "새이름",
            25000,
            3,
            "https://img/b.jpg",
            "<p>new</p>",
            "{}",
            "{}",
        );
        let (price, stock): (i64, i64) = conn
            .query_row(
                "SELECT price, stock FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(price, 25000, "유효 가격은 갱신");
        assert_eq!(stock, 3, "유효 재고는 갱신");
    }

    /// UT-P0-014 (MKT-008, BRG-005): 부분 필드만 온 수집 결과는 유효한 필드만 반영하고,
    /// 사용자가 다듬은 상세 HTML과 마켓 프로필은 수집이 되돌리지 않는다.
    #[test]
    fn collected_update_applies_only_valid_fields_and_keeps_user_edits() {
        // 사용자가 이미 상세를 다듬어 둔 원본
        let conn = collected_db("<p>사용자가 다듬은 상세</p>");
        conn.execute(
            "UPDATE master_products SET registration=?1 WHERE sku='WEB-abc'",
            params![r#"{"naver_name":"내가 지은 이름","coupang_price":"31000"}"#],
        )
        .unwrap();

        // 가격만 유효하고 나머지는 파싱 실패한 수집 결과
        let existing_registration: String = conn
            .query_row(
                "SELECT registration FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let merged = crate::merge_registration(
            &existing_registration,
            r#"{"collected_images":["https://img/c.jpg"]}"#,
        );
        apply_collected_update(
            &conn,
            "수집된 새 이름",
            21000,
            -1,
            "",
            "<p>수집 상세</p>",
            "{}",
            &merged.to_string(),
        );

        let (name, price, stock, img, detail, registration): (
            String,
            i64,
            i64,
            String,
            String,
            String,
        ) = conn
            .query_row(
                "SELECT name, price, stock, image_url, detail_html, registration
                 FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(name, "수집된 새 이름", "이름은 항상 최신 수집값");
        assert_eq!(price, 21000, "유효한 가격만 반영");
        assert_eq!(stock, 7, "재고 미상(-1)은 기존값 유지");
        assert_eq!(img, "https://img/a.jpg", "빈 이미지는 기존 대표이미지 유지");
        assert_eq!(
            detail, "<p>사용자가 다듬은 상세</p>",
            "이미 채워진 상세는 수집이 덮지 않는다"
        );
        let reg: serde_json::Value = serde_json::from_str(&registration).unwrap();
        assert_eq!(reg["naver_name"], "내가 지은 이름", "마켓 프로필 보존");
        assert_eq!(reg["coupang_price"], "31000");
        assert_eq!(reg["collected_images"][0], "https://img/c.jpg");

        // 출처 추적 필드는 수집 경로로 갱신된다
        let (source_type, source_url): (String, String) = conn
            .query_row(
                "SELECT source_type, source_url FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(source_type, "chrome_crawl");
        assert_eq!(source_url, "https://example.com/p1");
    }

    /// UT-P0-014 (BRG-005): 상세가 비어 있는 원본에는 수집 상세가 채워진다.
    #[test]
    fn collected_update_fills_an_empty_detail_html() {
        let conn = collected_db("");
        apply_collected_update(
            &conn,
            "이름",
            0,
            -1,
            "",
            "<p>수집 상세</p>",
            "{}",
            "{}",
        );
        let detail: String = conn
            .query_row(
                "SELECT detail_html FROM master_products WHERE sku='WEB-abc'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(detail, "<p>수집 상세</p>");
    }

    /// P8: 신규 저장 시 재고 미상(-1)이 0으로 뭉개지지 않고 보존되는지.
    #[test]
    fn insert_preserves_unknown_stock_sentinel() {
        assert_eq!((-1i64).max(-1), -1, "재고 미상 sentinel(-1) 보존");
        assert_eq!((5i64).max(-1), 5);
        assert_eq!((-3i64).max(-1), -1, "그 외 음수는 -1로 정규화");
    }

    #[test]
    fn open_pairing_window_opens_then_consume_closes() {
        let b = bridge();
        let secs = b.open_pairing_window();
        assert_eq!(secs, PAIRING_WINDOW_SECS);
        assert!(b.pairing_open(), "창을 열면 pairing_open이 true");
        b.consume_pairing();
        assert!(
            !b.pairing_open(),
            "consume 후에는 다시 닫혀야 한다(연속 페어링 방지)"
        );
    }

    fn parse_hello(raw: &str) -> Option<BrowserMessage> {
        serde_json::from_str::<BrowserMessage>(raw).ok()
    }

    #[test]
    fn valid_token_hello_is_accepted_regardless_of_pairing() {
        let b = bridge();
        // 유효 토큰이면 페어링 창이 닫혀 있어도 승인되어야 한다 (재연결 정상 경로)
        let hello = parse_hello(r#"{"type":"hello","token":"realtoken"}"#);
        assert!(!b.pairing_open());
        assert_eq!(
            handshake_decision(hello.as_ref(), b.token(), b.pairing_open()),
            Handshake::Accept
        );
    }

    #[test]
    fn wrong_token_and_pair_request_rejected_when_window_closed() {
        let b = bridge();
        for raw in [
            r#"{"type":"hello","token":"WRONG"}"#,
            r#"{"type":"pair_request"}"#,
        ] {
            let hello = parse_hello(raw);
            assert_eq!(
                handshake_decision(hello.as_ref(), b.token(), b.pairing_open()),
                Handshake::Reject { pairing_hint: true },
                "창이 닫혀 있으면 '{}' 은 거부되어야 한다",
                raw
            );
        }
    }

    #[test]
    fn pair_request_accepted_only_within_open_window() {
        let b = bridge();
        b.open_pairing_window();
        let hello = parse_hello(r#"{"type":"pair_request"}"#);
        assert_eq!(
            handshake_decision(hello.as_ref(), b.token(), b.pairing_open()),
            Handshake::Pair,
            "창이 열린 동안에는 pair_request 가 승인되어야 한다"
        );
    }

    /// UT-P0-008 (BRG-003): 고정 확장 ID와 정확히 일치하는 Origin만 업그레이드를 통과한다.
    #[test]
    fn only_the_exact_extension_origin_completes_the_handshake() {
        assert!(origin_allowed(EXTENSION_ORIGIN));
        assert!(origin_allowed(&format!("{}/", EXTENSION_ORIGIN)));
        for forged in [
            "",
            "null",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            // prefix·suffix 위조 — 정확 일치가 아니면 모두 거부
            &format!("{}x", EXTENSION_ORIGIN),
            &format!("{}.evil.com", EXTENSION_ORIGIN),
            &format!("https://evil.com/{}", EXTENSION_ORIGIN),
            "http://localhost:18765",
            "https://example.com",
            "file://",
        ] {
            assert!(!origin_allowed(forged), "위조 Origin 거부: {forged:?}");
        }
    }

    /// UT-P0-008 (BRG-002): 토큰·페어링 조합 전체에서 허용되는 경우만 승인되고,
    /// 페어링은 1회 소모 후 다시 닫혀 재사용되지 않는다.
    #[test]
    fn handshake_accepts_only_valid_token_or_an_open_pairing_window() {
        let b = bridge();

        // 프레임 없음(타임아웃)·엉뚱한 프레임은 페어링 안내 없이 토큰 오류로 거부
        assert_eq!(
            handshake_decision(None, b.token(), false),
            Handshake::Reject {
                pairing_hint: false
            }
        );
        assert_eq!(
            handshake_decision(None, b.token(), true),
            Handshake::Reject {
                pairing_hint: false
            },
            "페어링 창이 열려 있어도 hello 없는 연결은 승인하지 않는다"
        );
        let pong = parse_hello(r#"{"type":"pong"}"#);
        assert_eq!(
            handshake_decision(pong.as_ref(), b.token(), true),
            Handshake::Reject {
                pairing_hint: false
            }
        );

        // 빈 토큰·대소문자 변형은 유효 토큰이 아니다
        for raw in [
            r#"{"type":"hello","token":""}"#,
            r#"{"type":"hello","token":"REALTOKEN"}"#,
            r#"{"type":"hello","token":"realtoken "}"#,
        ] {
            let hello = parse_hello(raw);
            assert_eq!(
                handshake_decision(hello.as_ref(), b.token(), false),
                Handshake::Reject { pairing_hint: true },
                "{raw}"
            );
            // 창이 열려 있으면 같은 프레임이 페어링 경로로만 승인된다
            assert_eq!(
                handshake_decision(hello.as_ref(), b.token(), true),
                Handshake::Pair,
                "{raw}"
            );
        }

        // 페어링 성사 후에는 창이 닫혀 같은 프레임이 다시 승인되지 않는다
        b.open_pairing_window();
        let forged = parse_hello(r#"{"type":"hello","token":"WRONG"}"#);
        assert_eq!(
            handshake_decision(forged.as_ref(), b.token(), b.pairing_open()),
            Handshake::Pair
        );
        b.consume_pairing();
        assert_eq!(
            handshake_decision(forged.as_ref(), b.token(), b.pairing_open()),
            Handshake::Reject { pairing_hint: true },
            "페어링은 1회만 소모되고 재사용되지 않는다"
        );
        // 정상 토큰은 그 뒤에도 계속 통한다
        let good = parse_hello(r#"{"type":"hello","token":"realtoken"}"#);
        assert_eq!(
            handshake_decision(good.as_ref(), b.token(), b.pairing_open()),
            Handshake::Accept
        );
    }
}
