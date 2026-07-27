#![recursion_limit = "256"]

mod ai;
mod browser_bridge;
mod cloudflare;
mod db;
mod detail_html;
mod markets;

use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{Emitter, Manager, State};
use tauri_plugin_shell::ShellExt;
#[cfg(not(debug_assertions))]
use tauri_plugin_updater::UpdaterExt;

pub struct AppState {
    db: Mutex<Connection>,
}

/// Chrome 확장 설정 화면에서 읽는 로컬 브리지 정보.
#[tauri::command]
fn browser_bridge_config(bridge: State<'_, browser_bridge::BrowserBridge>) -> browser_bridge::BrowserBridgeConfig {
    browser_bridge::BrowserBridgeConfig {
        endpoint: "ws://127.0.0.1:18765".into(),
        token: bridge.token().to_string(),
        connected: bridge.connected(),
    }
}

/// 사용자가 앱에서 확장 페어링을 명시적으로 허용한다 (2분 창). 이 시간 안에 붙는 확장만 인증된다.
#[tauri::command]
fn browser_bridge_open_pairing(bridge: State<'_, browser_bridge::BrowserBridge>) -> Result<String, String> {
    let secs = bridge.open_pairing_window();
    Ok(format!(
        "{}초 동안 확장 연결을 허용합니다 — 지금 Chrome 확장 팝업에서 [연결]을 눌러 주세요",
        secs
    ))
}

/// 확장에 현재 활성 탭의 상품 수집을 요청한다. 수집 결과는 즉시 원본상품으로 저장된다.
/// mode: new(기본) | update(전체 갱신, 승인 diff) | price_stock(가격·재고만 — 일일 재수집용)
#[tauri::command]
fn browser_collect_active_tab(
    bridge: State<'_, browser_bridge::BrowserBridge>,
    mode: Option<String>,
) -> Result<String, String> {
    let mode = mode.unwrap_or_else(|| "new".into());
    if !matches!(mode.as_str(), "new" | "update" | "price_stock") {
        return Err("허용되지 않은 수집 모드입니다".into());
    }
    bridge.send_command(
        serde_json::json!({ "type": "command", "command": "collect_active_tab", "mode": mode }),
    )?;
    Ok("Chrome 확장에 현재 탭 수집을 요청했습니다".into())
}

/// 앱에서 Chrome 탭을 제어할 때 사용하는 제한된 명령 인터페이스.
#[tauri::command]
fn browser_control(
    bridge: State<'_, browser_bridge::BrowserBridge>,
    command: String,
    url: Option<String>,
) -> Result<String, String> {
    let command = command.trim();
    if !matches!(command, "collect_active_tab" | "reload_active_tab" | "navigate_active_tab" | "get_active_tab" | "reload_extension") {
        return Err("허용되지 않은 브라우저 명령입니다".into());
    }
    let url = url.unwrap_or_default().trim().to_string();
    if command == "navigate_active_tab" {
        let parsed = reqwest::Url::parse(&url).map_err(|_| "이동 URL 형식이 올바르지 않습니다")?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err("http/https 주소만 이동할 수 있습니다".into());
        }
    }
    bridge.send_command(serde_json::json!({ "type": "command", "command": command, "url": url }))?;
    Ok("Chrome 확장에 브라우저 명령을 전달했습니다".into())
}

/// 공식 안내 링크 허용 목록 (COM-005) — 여기 없는 호스트는 앱이 열지 않는다.
const APPROVED_LINK_DOMAINS: [&str; 12] = [
    "sell.smartstore.naver.com",
    "api.commerce.naver.com",
    "wing.coupang.com",
    "partners.coupang.com",
    "developers.cloudflare.com",
    "dash.cloudflare.com",
    // 마켓 공지사항 (CS 페이지 → 공지 클릭)
    "developers.coupangcorp.com",
    "github.com",
    "apicenter.commerce.naver.com",
    // 배포된 마켓 상품 페이지 / 판매자센터
    "smartstore.naver.com",
    "coupang.com",
    "11st.co.kr",
];

/// 공식 안내 링크 검증 (COM-005) — HTTPS이고 허용 도메인이어야 한다.
fn approved_external_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "링크 주소가 올바르지 않습니다")?;
    if parsed.scheme() != "https" {
        return Err("보안을 위해 HTTPS 공식 링크만 열 수 있습니다".into());
    }
    let host = parsed.host_str().unwrap_or_default();
    if !APPROVED_LINK_DOMAINS
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{}", domain)))
    {
        return Err("등록된 공식 안내 링크만 열 수 있습니다".into());
    }
    Ok(())
}

/// 사용자가 입력한 소싱처 링크 검증 (COM-005) — http/https만 허용한다.
fn allowed_source_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "링크 주소가 올바르지 않습니다")?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err("http/https 링크만 열 수 있습니다".into());
    }
    Ok(())
}

/// API 키 발급 등 공식 외부 페이지를 기본 브라우저로 연다.
#[tauri::command]
fn open_external_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    approved_external_url(&url)?;
    app.shell().open(url, None).map_err(|e| e.to_string())
}

/// 사용자가 저장한 소싱처 URL 열기 — https만 허용 (도메인 제한 없음, 사용자 입력 링크)
#[tauri::command]
fn open_source_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    allowed_source_url(&url)?;
    app.shell().open(url.trim(), None).map_err(|e| e.to_string())
}

/// 상세페이지 미리보기 — 조립된 HTML을 임시 파일로 저장해 기본 브라우저에서 연다.
/// 실제 마켓 상세처럼 흰 배경·가운데 860px 컬럼으로 감싼다.
#[tauri::command]
fn open_detail_preview(app: tauri::AppHandle, id: i64, title: String, html: String) -> Result<(), String> {
    let esc_title: String = title
        .chars()
        .map(|c| match c {
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '&' => "&amp;".to_string(),
            _ => c.to_string(),
        })
        .collect();
    let doc = format!(
        concat!(
            "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<title>{} — 상세페이지 미리보기</title>",
            "<style>body{{margin:0;background:#f4f4f6;font-family:'Apple SD Gothic Neo','Malgun Gothic',sans-serif;color:#111}}",
            ".pv-wrap{{max-width:860px;margin:0 auto;background:#fff;min-height:100vh;padding:28px 24px 80px;box-shadow:0 0 24px rgba(0,0,0,.08);text-align:center}}",
            ".pv-bar{{max-width:860px;margin:0 auto;padding:10px 24px;font-size:12px;color:#666}}",
            ".pv-wrap img{{display:block;max-width:100%;height:auto;margin-left:auto!important;margin-right:auto!important}}</style></head><body>",
            "<div class=\"pv-bar\">👁 상세페이지 미리보기 — {} · 배포 시 이미지는 공개 URL로 변환되어 이 순서 그대로 등록됩니다</div>",
            "<div class=\"pv-wrap\">{}</div></body></html>"
        ),
        esc_title, esc_title, html
    );
    let path = std::env::temp_dir().join(format!("dta_preview_{}.html", id));
    std::fs::write(&path, doc).map_err(|e| e.to_string())?;
    // 내부 브라우저 창으로 표시 — 이미 열려 있으면 같은 창에서 새 내용으로 이동
    let url = tauri::Url::from_file_path(&path).map_err(|_| "미리보기 경로 변환 실패".to_string())?;
    let label = format!("detail-preview-{}", id);
    if let Some(w) = app.get_webview_window(&label) {
        w.eval(&format!(
            "location.replace({})",
            serde_json::to_string(url.as_str()).map_err(|e| e.to_string())?
        ))
        .map_err(|e| e.to_string())?;
        let _ = w.set_focus();
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(&app, &label, tauri::WebviewUrl::External(url))
        .title(format!("👁 상세페이지 미리보기 — {}", title.trim()))
        .inner_size(940.0, 1020.0)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 원격 전용 DB 모드의 런타임 상태 — 부팅 시 원격 로드에 실패하면 업로드를 막는다 (빈 DB로 원격을 덮는 사고 방지)
pub struct RemoteSync {
    active: std::sync::atomic::AtomicBool,
    /// 이 세션이 편집 권한(리스)을 가졌는지. false면 조회 전용(다른 컴퓨터가 사용 중).
    editor: std::sync::atomic::AtomicBool,
    /// 현재 편집 리스를 쥔 컴퓨터 이름 (조회 전용일 때 안내용).
    holder: std::sync::Mutex<String>,
}

/// 동시 편집 잠금 키 — R2에 현재 편집 중인 컴퓨터의 리스를 저장한다.
const SESSION_LOCK_KEY: &str = "db/session-lock.json";
/// 리스 만료(초) — 이 시간 동안 갱신이 없으면 다른 컴퓨터가 편집권을 가져갈 수 있다.
const SESSION_LOCK_TTL: i64 = 90;

/// 리스 판정 결과 — I/O 없이 결정되는 부분만 분리해 단위 테스트한다.
#[derive(Debug, PartialEq, Eq)]
enum LeaseDecision {
    /// 내가 편집자 — 리스를 갱신(PUT)한다
    TakeLease,
    /// 다른 컴퓨터가 최근에 쥐고 있음 — 조회 전용이며 PUT 하지 않는다
    ReadOnly(String),
}

/// 원격 리스 문서와 현재 시각으로 편집 권한을 판정한다 (순수 함수 — 네트워크 없음).
fn lease_decision(current: Option<&serde_json::Value>, me: &str, now: i64) -> LeaseDecision {
    if let Some(lease) = current {
        let device = lease.get("device").and_then(|v| v.as_str()).unwrap_or("");
        let ts = lease.get("ts").and_then(|v| v.as_i64()).unwrap_or(0);
        if device != me && !device.is_empty() && (now - ts) < SESSION_LOCK_TTL {
            // 다른 컴퓨터가 최근에 쥐고 있음 → 조회 전용
            return LeaseDecision::ReadOnly(device.to_string());
        }
    }
    LeaseDecision::TakeLease
}

/// 편집 리스를 확인/갱신한다. 반환: (내가 편집자인가, 현재 리스 보유 컴퓨터).
/// 리스가 없거나·만료됐거나·내 것이면 내가 갱신해 편집자가 되고, 다른 컴퓨터가 최근에 쥐고 있으면 조회 전용이 된다.
async fn refresh_session_lease(cf: &cloudflare::R2Config, bucket: &str, me: &str) -> (bool, String) {
    let now = chrono::Utc::now().timestamp();
    let current = cloudflare::r2_get(cf, bucket, SESSION_LOCK_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|(bytes, _)| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    match lease_decision(current.as_ref(), me, now) {
        LeaseDecision::ReadOnly(holder) => (false, holder),
        LeaseDecision::TakeLease => {
            // 내가 편집자 — 리스 갱신
            let body = serde_json::json!({ "device": me, "ts": now })
                .to_string()
                .into_bytes();
            let _ = cloudflare::r2_put(cf, bucket, SESSION_LOCK_KEY, body, "application/json").await;
            (true, me.to_string())
        }
    }
}

/// 원격 스냅샷을 실행 중인 앱 DB에 적용하되 주문 개인정보는 로컬에 보존한다.
fn apply_remote_snapshot(handle: &tauri::AppHandle, bytes: &[u8]) -> Result<i64, String> {
    let state = handle.state::<AppState>();
    let outcome = match state.db.lock() {
        Ok(mut db) => {
            stash_local_orders(&db)?;
            let result = restore_into(&mut db, bytes).and_then(|_| {
                db::init_schema(&db)?;
                restore_stashed_orders(&db)?;
                db.query_row("SELECT total_changes()", [], |r| r.get::<_, i64>(0))
                    .map_err(|e| e.to_string())
            });
            if result.is_err() {
                let _ = restore_stashed_orders(&db);
            }
            result
        }
        Err(_) => Err("DB 잠금 실패".to_string()),
    };
    outcome
}

/// D1 원장의 writer 식별용 — 이 컴퓨터의 호스트명 (실패 시 "unknown")
/// AI 모델 기본값 — 가장 저렴한 GPT-5.6 Luna ($1/$6 per 1M). 설정에서 상향 가능.
fn default_ai_model() -> String {
    "gpt-5.6-luna".into()
}

/// AI 에포트 기본값 — gpt-5.6 모델이 지원하는 최저값 low(minimal 미지원). 설정에서 상향 가능.
fn default_ai_effort() -> String {
    "low".into()
}

fn hostname_label() -> String {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn remote_snapshot(conn: &Connection, label: &str) -> Result<std::path::PathBuf, String> {
    // 구버전 앱 가드 — 이 DB가 앱보다 새 스키마면 원격을 덮지 않는다 (스키마 역행·데이터 유실 방지)
    if db::schema_newer_than_app(conn) {
        return Err(
            "이 컴퓨터의 앱이 구버전입니다 — 새 스키마 DB로 원격을 덮지 않도록 원격 갱신을 중단했습니다. 앱을 업데이트하세요."
                .into(),
        );
    }
    let path = std::env::temp_dir().join(format!(
        "dta_{}_{}_{}.db",
        label,
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let _ = std::fs::remove_file(&path);
    let sql = format!(
        "VACUUM INTO '{}'",
        path.display().to_string().replace('\'', "''")
    );
    conn.execute_batch(&sql)
        .map_err(|e| format!("DB 스냅샷 실패: {e}"))?;
    let snapshot = Connection::open(&path).map_err(|e| e.to_string())?;
    snapshot
        .execute_batch("PRAGMA secure_delete=ON; DELETE FROM orders; VACUUM;")
        .map_err(|e| format!("주문 개인정보 제거 실패: {e}"))?;
    let remaining: i64 = snapshot
        .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if remaining != 0 {
        return Err("원격 스냅샷에 주문 데이터가 남아 업로드를 중단했습니다".into());
    }
    // 버전 메타 각인 — 어느 앱 버전·스키마 리비전이 언제 만든 스냅샷인지 원격에서 추적 가능
    let _ = snapshot.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS sync_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO sync_meta (key, value) VALUES
             ('app_version', '{}'), ('schema_revision', '{}'), ('created_at', datetime('now'))
         ON CONFLICT(key) DO UPDATE SET value = excluded.value;
         PRAGMA user_version = {};",
        env!("CARGO_PKG_VERSION"),
        db::SCHEMA_REVISION,
        db::SCHEMA_REVISION
    ));
    drop(snapshot);
    Ok(path)
}

fn stash_local_orders(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "DROP TABLE IF EXISTS temp.local_orders;
         CREATE TEMP TABLE local_orders AS
         SELECT id, account_id, order_no, product, qty, amount, buyer, status, date,
                receiver, phone, address, memo, stock_synced
         FROM main.orders;",
    )
    .map_err(|e| format!("로컬 주문 임시 보관 실패: {e}"))
}

fn restore_stashed_orders(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "DELETE FROM main.orders;
         INSERT OR REPLACE INTO main.orders
           (id, account_id, order_no, product, qty, amount, buyer, status, date,
            receiver, phone, address, memo, stock_synced)
         SELECT id, account_id, order_no, product, qty, amount, buyer, status, date,
                receiver, phone, address, memo, stock_synced
         FROM temp.local_orders;
         DROP TABLE temp.local_orders;",
    )
    .map_err(|e| format!("로컬 주문 복원 실패: {e}"))
}


/// 다운로드한 스냅샷 바이트를 실행 중인 커넥션 안으로 복원 (backup API — 커넥션 유지)
fn restore_into(conn: &mut Connection, bytes: &[u8]) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("dta_dl_{}.db", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    let result = (|| {
        let src = Connection::open(&tmp).map_err(|e| e.to_string())?;
        let backup = rusqlite::backup::Backup::new(&src, conn).map_err(|e| e.to_string())?;
        backup
            .run_to_completion(128, std::time::Duration::from_millis(2), None)
            .map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

fn open_local_db_or_memory(
    preferred: &std::path::Path,
    default_path: &std::path::Path,
) -> Result<Connection, String> {
    match db::open(preferred) {
        Ok(conn) => return Ok(conn),
        Err(e) => eprintln!(
            "[local-db] 지정 DB 열기 실패({}) — 기본 로컬 DB로 폴백: {}",
            preferred.display(),
            e
        ),
    }
    if preferred != default_path {
        match db::open(default_path) {
            Ok(conn) => return Ok(conn),
            Err(e) => eprintln!(
                "[local-db] 기본 DB 열기 실패({}) — 임시 메모리 DB로 폴백: {}",
                default_path.display(),
                e
            ),
        }
    }
    let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
    db::init_schema(&conn)?;
    Ok(conn)
}

/// 부팅 시 내려받은 원격 스냅샷을 로컬에 적용할지 결정한다 (순수 판정 — I/O 없음).
#[derive(Debug, PartialEq, Eq)]
enum BootApply {
    /// 원격이 이 앱보다 새 스키마 — 적용하지 않고 로컬 유지 (스키마 역행 방지)
    KeepLocalNewerRemoteSchema,
    /// 로컬 자격증명이 더 많음 — 로컬을 시드로 유지하고 곧 원격을 갱신
    KeepLocalMoreCredentials,
    /// 원격 스냅샷 적용
    ApplyRemote,
}

fn boot_apply_decision(
    remote_revision: i64,
    app_revision: i64,
    local_credentials: i64,
    remote_credentials: i64,
) -> BootApply {
    if remote_revision > app_revision {
        BootApply::KeepLocalNewerRemoteSchema
    } else if local_credentials > remote_credentials {
        BootApply::KeepLocalMoreCredentials
    } else {
        BootApply::ApplyRemote
    }
}

/// 로컬/원격 우선순위 비교에 쓰는 마켓 자격증명 수.
/// 지원 종료된 11번가는 제외한다 — 옛 로컬 파일이 11번가 계정 수로 이겨 원격 최신을 덮는 사고를 막는다.
fn count_market_credentials(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM accounts WHERE credentials != '{}' AND market != '11번가'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// 업로드 직전 D1 세대 검사 결과 (순수 판정 — 네트워크 없음).
#[derive(Debug, PartialEq, Eq)]
enum UploadGate {
    /// 원격 세대가 앞서고 내용도 다름 — 업로드를 보류하고 먼저 수신한다
    ReceiveFirst,
    /// 내 업로드 진행
    Upload,
}

fn upload_gate(
    my_version: i64,
    remote_version: i64,
    remote_hash: &str,
    last_hash: Option<&str>,
) -> UploadGate {
    if my_version >= 0 && remote_version > my_version && last_hash != Some(remote_hash) {
        UploadGate::ReceiveFirst
    } else {
        UploadGate::Upload
    }
}

fn choose_boot_connection(
    remote_attempt: Option<Result<Connection, String>>,
    preferred_local: &std::path::Path,
    default_local: &std::path::Path,
) -> Result<(Connection, bool), String> {
    match remote_attempt {
        Some(Ok(conn)) => Ok((conn, true)),
        Some(Err(e)) => {
            eprintln!(
                "[remote-db] 원격 DB 초기화 실패 — 이 세션은 로컬 DB로 동작하며 자동 업로드는 꺼집니다: {}",
                e
            );
            open_local_db_or_memory(preferred_local, default_local).map(|conn| (conn, false))
        }
        None => open_local_db_or_memory(preferred_local, default_local).map(|conn| (conn, false)),
    }
}

#[cfg(test)]
mod registration_merge_tests {
    use super::*;

    #[test]
    fn account_market_values_survive_partial_editor_save() {
        let existing = r#"{"account_7_price":"99000","account_7_sale_price":"88000","account_7_stock":"5","brand":"old"}"#;
        let incoming = r#"{"brand":"new","source_sale_price":"87000"}"#;
        let merged = merge_registration(existing, incoming);
        assert_eq!(merged["account_7_price"], "99000");
        assert_eq!(merged["account_7_sale_price"], "88000");
        assert_eq!(merged["account_7_stock"], "5");
        assert_eq!(merged["brand"], "new");
        assert_eq!(merged["source_sale_price"], "87000");
    }

    #[test]
    fn account_market_values_survive_master_editor_save() {
        let existing = r#"{"account_3_price":"120000","account_3_sale_price":"99000","account_3_stock":"11","brand":"old"}"#;
        let incoming = r#"{"brand":"new","naver_price":"125000"}"#;
        let merged = merge_registration(existing, incoming);
        assert_eq!(merged["account_3_price"], "120000");
        assert_eq!(merged["account_3_sale_price"], "99000");
        assert_eq!(merged["account_3_stock"], "11");
        assert_eq!(merged["brand"], "new");
        assert_eq!(merged["naver_price"], "125000");
    }

}

#[cfg(test)]
mod boot_db_tests {
    use super::*;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "dta_boot_test_{}_{}_{}",
            label,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn has_core_schema(conn: &Connection) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='master_products'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
            == 1
    }

    #[test]
    fn missing_database_is_created_for_first_run() {
        let dir = temp_dir("first_run");
        let path = dir.join("smartku.db");
        let (conn, remote_active) = choose_boot_connection(None, &path, &path).unwrap();
        assert!(!remote_active);
        assert!(path.is_file());
        assert!(has_core_schema(&conn));
        drop(conn);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remote_failure_falls_back_to_local_database() {
        let dir = temp_dir("remote_failure");
        let path = dir.join("smartku.db");
        let (conn, remote_active) = choose_boot_connection(
            Some(Err("offline".into())),
            &path,
            &path,
        )
        .unwrap();
        assert!(!remote_active);
        assert!(path.is_file());
        assert!(has_core_schema(&conn));
        drop(conn);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unusable_database_path_still_opens_memory_database() {
        let dir = temp_dir("memory_fallback");
        let blocker = dir.join("not-a-directory");
        std::fs::write(&blocker, b"file").unwrap();
        let impossible = blocker.join("smartku.db");
        let (conn, remote_active) = choose_boot_connection(None, &impossible, &impossible).unwrap();
        assert!(!remote_active);
        assert!(has_core_schema(&conn));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remote_snapshot_excludes_order_rows_and_personal_values() {
        let dir = temp_dir("safe_snapshot");
        let source = dir.join("local.db");
        let conn = db::open(&source).unwrap();
        conn.execute("INSERT INTO businesses (id, name) VALUES (1, '사업자')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (1, 1, '쿠팡', '계정')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orders
               (account_id, order_no, product, qty, amount, buyer, status, date,
                receiver, phone, address, memo)
             VALUES (1, 'ORDER-PRIVATE-91', '상품', 1, 1000, '구매자비밀값', '결제완료',
                     '2026-07-19', '수령인비밀값', '01012345678', '비밀주소값', '비밀메모값')",
            [],
        )
        .unwrap();

        let snapshot_path = remote_snapshot(&conn, "test_safe").unwrap();
        let snapshot = Connection::open(&snapshot_path).unwrap();
        let count: i64 = snapshot
            .query_row("SELECT COUNT(*) FROM orders", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
        drop(snapshot);
        let bytes = std::fs::read(&snapshot_path).unwrap();
        for secret in [
            "ORDER-PRIVATE-91",
            "구매자비밀값",
            "수령인비밀값",
            "01012345678",
            "비밀주소값",
            "비밀메모값",
        ] {
            assert!(!bytes.windows(secret.len()).any(|window| window == secret.as_bytes()));
        }
        let _ = std::fs::remove_file(snapshot_path);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stashed_local_orders_are_restored() {
        let dir = temp_dir("preserve_orders");
        let local = db::open(&dir.join("local.db")).unwrap();
        local.execute("INSERT INTO businesses (id, name) VALUES (1, '로컬')", [])
            .unwrap();
        local.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (1, 1, '쿠팡', '로컬')",
            [],
        )
        .unwrap();
        local.execute(
            "INSERT INTO orders
               (account_id, order_no, product, qty, amount, buyer, status, date,
                receiver, phone, address, memo)
             VALUES (1, 'LOCAL-ORDER', '상품', 1, 1, '구매자', '결제완료',
                     '2026-07-19', '수령인', '01011112222', '주소', '메모')",
            [],
        )
        .unwrap();
        stash_local_orders(&local).unwrap();
        local.execute("DELETE FROM orders", []).unwrap();
        restore_stashed_orders(&local).unwrap();
        let order_no: String = local
            .query_row("SELECT order_no FROM orders", [], |row| row.get(0))
            .unwrap();
        assert_eq!(order_no, "LOCAL-ORDER");
        drop(local);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UT-P0-001 (PRIV-001, SYNC-003): 원격 스냅샷 적용 후에도 로컬 주문은 살아남고
    /// 원격의 비주문 데이터는 모두 반영돼야 한다.
    #[test]
    fn remote_restore_keeps_local_orders_and_applies_remote_rows() {
        let dir = temp_dir("restore_round_trip");

        // 다른 컴퓨터가 만든 원격 스냅샷 — 계정·상품이 있고 주문은 제거된 상태
        let remote_path = dir.join("remote.db");
        let remote = db::open(&remote_path).unwrap();
        remote
            .execute("INSERT INTO businesses (id, name) VALUES (1, '원격사업자')", [])
            .unwrap();
        remote
            .execute(
                "INSERT INTO accounts (id, business_id, market, label) VALUES (1, 1, '쿠팡', '원격계정')",
                [],
            )
            .unwrap();
        remote
            .execute(
                "INSERT INTO orders
                   (account_id, order_no, product, qty, amount, buyer, status, date)
                 VALUES (1, 'REMOTE-ORDER', '원격상품', 1, 100, '원격구매자', '결제완료', '2026-07-20')",
                [],
            )
            .unwrap();
        let snapshot_path = remote_snapshot(&remote, "test_round_trip").unwrap();
        let bytes = std::fs::read(&snapshot_path).unwrap();
        drop(remote);

        // 이 컴퓨터의 로컬 DB — 주문 개인정보는 여기에만 있다
        let mut local = db::open(&dir.join("local.db")).unwrap();
        local
            .execute("INSERT INTO businesses (id, name) VALUES (1, '로컬사업자')", [])
            .unwrap();
        local
            .execute(
                "INSERT INTO accounts (id, business_id, market, label) VALUES (1, 1, '쿠팡', '로컬계정')",
                [],
            )
            .unwrap();
        local
            .execute(
                "INSERT INTO orders
                   (account_id, order_no, product, qty, amount, buyer, status, date,
                    receiver, phone, address, memo)
                 VALUES (1, 'MY-ORDER', '내상품', 2, 5000, '내구매자', '배송중',
                         '2026-07-21', '내수령인', '01099998888', '내주소', '내메모')",
                [],
            )
            .unwrap();

        stash_local_orders(&local).unwrap();
        restore_into(&mut local, &bytes).unwrap();
        db::init_schema(&local).unwrap();
        restore_stashed_orders(&local).unwrap();

        // 원격의 비주문 데이터가 반영됐다
        let account: String = local
            .query_row("SELECT label FROM accounts WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(account, "원격계정");
        // 원격 스냅샷의 주문은 애초에 비어 있었고, 로컬 주문만 그대로 남는다
        let orders: Vec<(String, String)> = local
            .prepare("SELECT order_no, phone FROM orders ORDER BY order_no")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(orders, vec![("MY-ORDER".into(), "01099998888".into())]);

        drop(local);
        let _ = std::fs::remove_file(snapshot_path);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UT-P0-002 (SYNC-002): 제한시간·오류는 로컬 활성 + 원격 업로드 비활성,
    /// 원격 로드에 성공한 세션만 업로드가 켜진다.
    #[test]
    fn remote_timeout_or_error_disables_upload_and_success_enables_it() {
        let dir = temp_dir("boot_outcomes");
        for message in [
            "원격 DB 시작 연결 제한 시간(8초) 초과",
            "R2 GET 실패: 500",
        ] {
            let path = dir.join(format!("local_{}.db", message.len()));
            let (conn, remote_active) =
                choose_boot_connection(Some(Err(message.into())), &path, &path).unwrap();
            assert!(!remote_active, "{message}: 원격 업로드가 꺼져야 한다");
            assert!(has_core_schema(&conn));
            drop(conn);
        }

        // 원격 로드 성공 — 이 세션만 원격 업로드를 허용한다
        let loaded = db::open(&dir.join("from_remote.db")).unwrap();
        let (conn, remote_active) =
            choose_boot_connection(Some(Ok(loaded)), &dir.join("unused.db"), &dir.join("unused.db"))
                .unwrap();
        assert!(remote_active);
        assert!(has_core_schema(&conn));
        drop(conn);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UT-P0-003 (SYNC-004): 지원 마켓 자격증명이 더 많을 때만 로컬 우선이고,
    /// 지원 종료된 11번가 계정 수는 비교에서 무시한다.
    #[test]
    fn local_wins_only_when_supported_market_credentials_are_more() {
        let dir = temp_dir("creds_priority");
        let conn = db::open(&dir.join("local.db")).unwrap();
        conn.execute("INSERT INTO businesses (id, name) VALUES (1, '사업자')", [])
            .unwrap();
        let add = |market: &str, creds: &str, id: i64| {
            conn.execute(
                "INSERT INTO accounts (id, business_id, market, label, credentials)
                 VALUES (?1, 1, ?2, '계정', ?3)",
                rusqlite::params![id, market, creds],
            )
            .unwrap();
        };
        add("쿠팡", r#"{"access_key":"k"}"#, 1);
        add("스마트스토어", "{}", 2); // 비어 있는 자격증명은 세지 않는다
        add("11번가", r#"{"api_key":"legacy"}"#, 3);
        add("11번가", r#"{"api_key":"legacy2"}"#, 4);
        assert_eq!(count_market_credentials(&conn), 1);

        // 11번가 잔재 2건을 빼면 로컬(1) < 원격(2) → 원격 적용
        assert_eq!(
            boot_apply_decision(db::SCHEMA_REVISION, db::SCHEMA_REVISION, 1, 2),
            BootApply::ApplyRemote
        );
        // 지원 마켓 키가 실제로 더 많을 때만 로컬 유지
        assert_eq!(
            boot_apply_decision(db::SCHEMA_REVISION, db::SCHEMA_REVISION, 3, 2),
            BootApply::KeepLocalMoreCredentials
        );
        // 같은 수면 원격 적용(remote-wins 기본 규칙)
        assert_eq!(
            boot_apply_decision(db::SCHEMA_REVISION, db::SCHEMA_REVISION, 2, 2),
            BootApply::ApplyRemote
        );
        // 원격이 더 새 스키마면 자격증명 수와 무관하게 적용하지 않는다
        assert_eq!(
            boot_apply_decision(db::SCHEMA_REVISION + 1, db::SCHEMA_REVISION, 0, 99),
            BootApply::KeepLocalNewerRemoteSchema
        );
        drop(conn);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UT-P0-004 (SYNC-005): 타 컴퓨터가 유효 리스를 쥐고 있으면 조회 전용이고,
    /// 만료·부재·내 리스면 편집권을 가져온다.
    #[test]
    fn edit_lease_is_read_only_only_while_another_device_holds_it() {
        let now = 1_800_000_000i64;
        let lease = |device: &str, ts: i64| serde_json::json!({ "device": device, "ts": ts });

        assert_eq!(
            lease_decision(Some(&lease("other-mac", now - 10)), "my-mac", now),
            LeaseDecision::ReadOnly("other-mac".into())
        );
        assert_eq!(
            lease_decision(
                Some(&lease("other-mac", now - (SESSION_LOCK_TTL - 1))),
                "my-mac",
                now
            ),
            LeaseDecision::ReadOnly("other-mac".into())
        );
        // 만료된 타 컴퓨터 리스는 가져올 수 있다
        assert_eq!(
            lease_decision(
                Some(&lease("other-mac", now - SESSION_LOCK_TTL)),
                "my-mac",
                now
            ),
            LeaseDecision::TakeLease
        );
        // 내 리스 갱신, 리스 없음, 손상된 문서
        assert_eq!(
            lease_decision(Some(&lease("my-mac", now - 1)), "my-mac", now),
            LeaseDecision::TakeLease
        );
        assert_eq!(lease_decision(None, "my-mac", now), LeaseDecision::TakeLease);
        assert_eq!(
            lease_decision(Some(&serde_json::json!({})), "my-mac", now),
            LeaseDecision::TakeLease
        );
    }

    /// UT-P0-005 (SYNC-006): 원격 세대가 앞서고 내용도 다르면 업로드 전에 먼저 수신한다.
    #[test]
    fn newer_remote_generation_blocks_upload_until_received() {
        // 원격 세대 > 내 세대, 해시도 다름 → 수신 우선(낡은 로컬로 원격을 덮지 않는다)
        assert_eq!(
            upload_gate(4, 7, "remote-hash", Some("my-hash")),
            UploadGate::ReceiveFirst
        );
        // 같은 내용이면(이미 내가 올린 것) 그대로 업로드해도 안전
        assert_eq!(
            upload_gate(4, 7, "same-hash", Some("same-hash")),
            UploadGate::Upload
        );
        // 내 세대가 같거나 앞서면 업로드
        assert_eq!(upload_gate(7, 7, "h", None), UploadGate::Upload);
        assert_eq!(upload_gate(8, 7, "h", None), UploadGate::Upload);
        // 아직 세대를 모르면(-1) 첫 업로드를 막지 않는다
        assert_eq!(upload_gate(-1, 7, "h", None), UploadGate::Upload);
    }

    /// UT-P0-006 (REC-001): 손상·비-스마트쿠·미래 리비전 복구본은 거부하고,
    /// 검증만으로는 대상 DB를 건드리지 않는다.
    #[test]
    fn backup_validation_rejects_unusable_files_without_touching_anything() {
        let dir = temp_dir("backup_validate");

        // 정상 복구본
        let good = dir.join("good.db");
        let conn = db::open(&good).unwrap();
        conn.execute(
            "INSERT INTO master_products (name, sku, price, stock) VALUES ('상품', 'SKU-1', 10000, 5)",
            [],
        )
        .unwrap();
        drop(conn);
        assert_eq!(validate_backup_source(&good).unwrap(), 1);

        // 상품이 하나도 없는 백업
        let empty = dir.join("empty.db");
        drop(db::open(&empty).unwrap());
        assert!(validate_backup_source(&empty)
            .unwrap_err()
            .contains("상품 데이터가 없어"));

        // 스마트쿠 DB가 아닌 파일
        let alien = dir.join("alien.db");
        let other = Connection::open(&alien).unwrap();
        other
            .execute_batch("CREATE TABLE notes (id INTEGER PRIMARY KEY)")
            .unwrap();
        drop(other);
        assert!(validate_backup_source(&alien)
            .unwrap_err()
            .contains("스마트쿠 백업이 아닙니다"));

        // 손상 파일과 없는 파일
        let broken = dir.join("broken.db");
        std::fs::write(&broken, b"not a sqlite file at all").unwrap();
        assert!(validate_backup_source(&broken).is_err());
        assert!(validate_backup_source(&dir.join("missing.db")).is_err());

        // 이 앱보다 새 스키마의 백업 — 스키마 역행을 막기 위해 거부
        let future = dir.join("future.db");
        let conn = db::open(&future).unwrap();
        conn.execute(
            "INSERT INTO master_products (name, sku, price, stock) VALUES ('상품', 'SKU-2', 10000, 5)",
            [],
        )
        .unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {}", db::SCHEMA_REVISION + 1))
            .unwrap();
        drop(conn);
        assert!(validate_backup_source(&future)
            .unwrap_err()
            .contains("더 새 버전 앱의 백업"));

        // 검증은 읽기 전용 — 정상 복구본의 내용이 그대로다
        let after = db::open(&good).unwrap();
        let masters: i64 = after
            .query_row("SELECT COUNT(*) FROM master_products", [], |r| r.get(0))
            .unwrap();
        assert_eq!(masters, 1);
        drop(after);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UT-P0-007 (COM-006): UI 설정 응답에 브리지 페어링 토큰이 실려 나가지 않는다.
    #[test]
    fn settings_view_never_exposes_the_bridge_pairing_token() {
        let mut settings: AppSettings = serde_json::from_str("{}").unwrap();
        settings.browser_bridge_token = "BRIDGE-SECRET-TOKEN".into();
        settings.image_dir = "/tmp/images".into();
        let view = app_settings_view(&settings, "/data", "/tmp/images", true);

        assert!(view.get("browser_bridge_token").is_none());
        let text = serde_json::to_string(&view).unwrap();
        assert!(!text.contains("BRIDGE-SECRET-TOKEN"));
        assert_eq!(view["remote_active"], serde_json::json!(true));
    }
}

/// 키워드 수집용 내부 브라우저 창이 IPC로 보내는 응답 본문 보관함
#[derive(Default)]
pub struct KwInbox(std::sync::Arc<Mutex<HashMap<String, String>>>);

fn lock_db<'a>(
    state: &'a State<'_, AppState>,
) -> Result<std::sync::MutexGuard<'a, Connection>, String> {
    state.db.lock().map_err(|e| e.to_string())
}

/* ───────────────────────── 모델 (조회용, 조인 결과) ───────────────────────── */

#[derive(Serialize)]
struct Business {
    id: i64,
    name: String,
    biz_no: String,
}

#[derive(Serialize)]
struct Account {
    id: i64,
    business_id: i64,
    business_name: String,
    market: String,
    label: String,
    connected: bool,
    credentials: HashMap<String, String>,
}

#[derive(Serialize)]
struct OrderRow {
    id: i64,
    account_id: i64,
    order_no: String,
    product: String,
    qty: i64,
    amount: i64,
    buyer: String,
    status: String,
    date: String,
    receiver: String,
    phone: String,
    address: String,
    memo: String,
    market: String,
    account_label: String,
    business_id: i64,
    business_name: String,
}

#[derive(Serialize)]
struct ProductRow {
    id: i64,
    account_id: i64,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    status: String,
    image_url: String,
    detail_html: String,
    options: serde_json::Value,
    registration: serde_json::Value,
    detail_fetched: bool,
    market: String,
    account_label: String,
    business_id: i64,
    business_name: String,
    /// 이 계정에서 같은 상품명으로 판매된 수량 (취소 제외)
    sold: i64,
}

/// 옵션 그룹 배열 정규화 — {"groups":[{"title","items":[...]}],"combos":[...]} (최대 3그룹).
/// 구형 {"title","items"} 형태는 1그룹으로 변환해 호환한다. combos(조합별 입력값)는 있으면 보존.
fn norm_option_groups(v: &serde_json::Value) -> serde_json::Value {
    let combos = v["combos"].as_array().cloned().unwrap_or_default();
    if let Some(groups) = v["groups"].as_array() {
        let gs: Vec<serde_json::Value> = groups
            .iter()
            .filter(|g| g["items"].is_array())
            .take(3)
            .cloned()
            .collect();
        return serde_json::json!({ "groups": gs, "combos": combos });
    }
    if v.is_object() && v["items"].is_array() {
        let has_items = v["items"].as_array().map_or(false, |a| !a.is_empty());
        if has_items {
            return serde_json::json!({
                "groups": [{ "title": v["title"].as_str().unwrap_or("옵션"), "items": v["items"] }],
                "combos": combos
            });
        }
    }
    serde_json::json!({ "groups": [], "combos": combos })
}

/// options 컬럼(JSON) 파싱 — 마켓별 옵션 {"naver":{"groups":[...]},"coupang":{"groups":[...]}}로 정규화.
/// 구형 {"groups":[...]}·{"title","items"}는 두 마켓에 동일 복제해 호환한다.
fn parse_options(raw: &str) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(raw).unwrap_or(serde_json::json!({}));
    if v["naver"].is_object() || v["coupang"].is_object() {
        return serde_json::json!({
            "naver": norm_option_groups(&v["naver"]),
            "coupang": norm_option_groups(&v["coupang"]),
        });
    }
    let g = norm_option_groups(&v);
    serde_json::json!({ "naver": g.clone(), "coupang": g })
}

/// 마켓 이름 → options JSON의 마켓 키 (스마트스토어=naver, 그 외=coupang)
fn options_market_key(market: &str) -> &'static str {
    if market == "스마트스토어" { "naver" } else { "coupang" }
}

fn merge_market_options(
    current: &str,
    incoming: &str,
    market: &str,
    mirror_opposite: bool,
) -> String {
    let mut merged = parse_options(current);
    let source = parse_options(incoming);
    let key = options_market_key(market);
    let opposite = if key == "naver" { "coupang" } else { "naver" };
    let has_groups = |value: &serde_json::Value, side: &str| {
        value[side]["groups"].as_array().map_or(false, |groups| !groups.is_empty())
    };
    if has_groups(&source, key) {
        merged[key] = source[key].clone();
        if mirror_opposite || !has_groups(&merged, opposite) {
            merged[opposite] = source[key].clone();
        }
    }
    merged.to_string()
}

fn fill_linked_categories(
    db: &rusqlite::Connection,
    registration: &mut serde_json::Value,
) {
    let naver = registration["naver_category_id"].as_str().unwrap_or("").trim().to_string();
    let coupang = registration["coupang_category_code"].as_str().unwrap_or("").trim().to_string();
    if naver.is_empty() == coupang.is_empty() {
        return;
    }
    let linked: Option<(String, String)> = db.query_row(
        "SELECT naver_code, coupang_code FROM category_links
         WHERE (?1 != '' AND naver_code = ?1) OR (?2 != '' AND coupang_code = ?2)
         ORDER BY CASE WHEN naver_code != '' AND coupang_code != '' THEN 0 ELSE 1 END LIMIT 1",
        params![naver, coupang],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).ok();
    if let Some((naver_code, coupang_code)) = linked {
        if naver.is_empty() && !naver_code.is_empty() {
            registration["naver_category_id"] = serde_json::json!(naver_code);
        }
        if coupang.is_empty() && !coupang_code.is_empty() {
            registration["coupang_category_code"] = serde_json::json!(coupang_code);
        }
    }
}

fn fill_cross_market_defaults(
    registration: &mut serde_json::Value,
    source_market: &str,
    name: &str,
    price: i64,
) {
    let set_empty = |value: &mut serde_json::Value, key: &str, text: String| {
        if value[key].as_str().unwrap_or("").trim().is_empty() && !text.trim().is_empty() {
            value[key] = serde_json::json!(text);
        }
    };
    set_empty(registration, "naver_name", name.to_string());
    set_empty(registration, "coupang_name", name.to_string());
    if price > 0 {
        set_empty(registration, "naver_price", price.to_string());
        set_empty(registration, "coupang_price", price.to_string());
    }
    let (source_keywords, opposite_keywords) = if source_market == "쿠팡" {
        ("coupang_keywords", "naver_keywords")
    } else {
        ("naver_keywords", "coupang_keywords")
    };
    let keywords = registration[source_keywords].as_str().unwrap_or("").trim().to_string();
    if !keywords.is_empty() {
        set_empty(registration, opposite_keywords, keywords);
    }
}

/// 상품등록 설정(JSON)을 객체 형태로 정규화한다.
fn parse_registration(raw: &str) -> serde_json::Value {
    let v = serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({}));
    if v.is_object() { v } else { serde_json::json!({}) }
}

/// 편집 화면이 보내지 않은 계정별 마켓 값을 기존 registration에서 보존한다.
fn merge_registration(existing: &str, incoming: &str) -> serde_json::Value {
    let mut merged = parse_registration(existing);
    if let (Some(target), Some(source)) = (merged.as_object_mut(), parse_registration(incoming).as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    merged
}

fn registration_string(registration: &serde_json::Value, key: &str) -> String {
    registration[key]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn registration_number(registration: &serde_json::Value, key: &str) -> Option<i64> {
    registration[key].as_i64().or_else(|| {
        registration[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse().ok())
    })
}

fn registration_list(registration: &serde_json::Value, key: &str, limit: usize) -> Vec<String> {
    let mut values = if let Some(items) = registration[key].as_array() {
        items
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    } else {
        registration_string(registration, key)
            .split([',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    values.dedup();
    values.truncate(limit);
    values
}

fn apply_registration_profile(
    listing: &mut markets::NewListing,
    market: &str,
    creds: &mut HashMap<String, String>,
    registration: &serde_json::Value,
) {
    let prefix = match market {
        "스마트스토어" => "naver",
        "쿠팡" => "coupang",
        "11번가" => "elevenst",
        _ => "",
    };
    if !prefix.is_empty() {
        let name = registration_string(registration, &format!("{}_name", prefix));
        if !name.is_empty() {
            listing.name = name;
        }
        if let Some(price) = registration_number(registration, &format!("{}_price", prefix)) {
            if price > 0 {
                listing.price = price;
            }
        }
        // 마켓별 할인가 — 판매가보다 작을 때만 적용
        if let Some(sale) = registration_number(registration, &format!("{}_sale_price", prefix)) {
            if sale > 0 && sale < listing.price {
                listing.sale_price = sale;
            }
        }
    }

    let category = match market {
        "스마트스토어" => Some(("naver_category_id", "category_id")),
        "쿠팡" => Some(("coupang_category_code", "display_category_code")),
        "11번가" => Some(("elevenst_category_no", "disp_ctgr_no")),
        _ => None,
    };
    if let Some((source, target)) = category {
        let value = registration_string(registration, source);
        if !value.is_empty() {
            creds.insert(target.to_string(), value);
        }
    }

    // 쿠팡 노출상품명 — 등록상품명(sellerProductName)과 별도로 실제 노출되는 이름.
    if market == "쿠팡" {
        let display = registration_string(registration, "coupang_display_name");
        if !display.is_empty() {
            creds.insert("coupang_display_name".to_string(), display);
        }
    }

    for key in [
        "origin_area_code",
        "delivery_charge",
        "free_ship_over_amount",
        "return_charge",
        "exchange_charge",
        "outbound_days",
        // 상품별 출고지/반품지 — 입력 시 계정 기본값을 덮는다
        "outbound_location_id",
        "return_address_id",
        "outbound_place_code",
        "return_center_code",
    ] {
        let value = registration_string(registration, key);
        if !value.is_empty() {
            creds.insert(key.to_string(), value);
        }
    }

    // 계정별 판매가 할인율(%) — 상품별 마켓 가격(naver_price 등)이 지정되지 않았을 때만 적용.
    // 결과는 10원 단위 반올림.
    let explicit_price = !prefix.is_empty()
        && registration_number(registration, &format!("{}_price", prefix)).map_or(false, |p| p > 0);
    if !explicit_price {
        listing.price = adjusted_market_price(listing.price, creds);
    }
}

/// options JSON(정규화된 마켓별 형식) → 해당 마켓 등록용 옵션 그룹 목록 (최대 3그룹)
fn options_to_listing(v: &serde_json::Value, market: &str) -> Vec<markets::OptionGroup> {
    let empty = Vec::new();
    v[options_market_key(market)]["groups"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .take(3)
        .map(|g| markets::OptionGroup {
            title: g["title"].as_str().unwrap_or("옵션").to_string(),
            items: g["items"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter_map(|o| {
                    let value = o["value"].as_str().unwrap_or("").trim().to_string();
                    if value.is_empty() {
                        return None;
                    }
                    Some(markets::ListingOption {
                        value,
                        extra_price: o["price"].as_i64().unwrap_or(0),
                        stock: o["stock"].as_i64().unwrap_or(0),
                        image_url: o["image"].as_str().unwrap_or("").to_string(),
                    })
                })
                .collect(),
        })
        .filter(|g: &markets::OptionGroup| !g.items.is_empty())
        .collect()
}

/// options JSON → 조합별 직접 입력값(combos) 목록. 없으면 빈 목록(그룹에서 파생)
fn options_to_combos(v: &serde_json::Value, market: &str) -> Vec<markets::OptionCombination> {
    let empty = Vec::new();
    let key = options_market_key(market);
    // 이미지의 원본은 옵션그룹 값 — 조합은 값 매핑으로 이미지를 얻는다.
    // (조합에 직접 저장된 구형 이미지는 폴백으로만 인정)
    let mut value_image: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for g in v[key]["groups"].as_array().unwrap_or(&empty) {
        for it in g["items"].as_array().unwrap_or(&empty) {
            let val = it["value"].as_str().unwrap_or("").trim();
            let img = it["image"].as_str().unwrap_or("").trim();
            if !val.is_empty() && !img.is_empty() {
                value_image.entry(val.to_string()).or_insert_with(|| img.to_string());
            }
        }
    }
    v[key]["combos"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter_map(|c| {
            let values: Vec<String> = c["values"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter_map(|s| s.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .take(3)
                .collect();
            if values.is_empty() {
                return None;
            }
            let mapped = values
                .iter()
                .find_map(|val| value_image.get(val))
                .cloned()
                .unwrap_or_default();
            let direct = c["image"].as_str().unwrap_or("").trim().to_string();
            Some(markets::OptionCombination {
                values,
                extra_price: c["price"].as_i64().unwrap_or(0),
                stock: c["stock"].as_i64().unwrap_or(0).max(0),
                image_url: if mapped.is_empty() { direct } else { mapped },
                sku: c["sku"].as_str().unwrap_or("").trim().to_string(),
            })
        })
        .collect()
}

/// 등록에 사용된 옵션 그룹·조합을 로컬 저장용 options JSON으로 직렬화
fn listing_options_json(listing: &markets::NewListing) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "groups": listing.option_groups.iter().map(|g| serde_json::json!({
            "title": g.title,
            "items": g.items.iter().map(|o| serde_json::json!({
                "value": o.value, "price": o.extra_price, "stock": o.stock, "image": o.image_url
            })).collect::<Vec<_>>()
        })).collect::<Vec<_>>(),
        "combos": listing.option_combos.iter().map(|c| serde_json::json!({
            "values": c.values, "sku": c.sku, "price": c.extra_price, "stock": c.stock, "image": c.image_url
        })).collect::<Vec<_>>()
    }))
    .map_err(|e| e.to_string())
}

fn stock_status(stock: i64) -> &'static str {
    if stock == 0 {
        "품절"
    } else if stock <= 20 {
        "품절임박"
    } else {
        "판매중"
    }
}

/* ───────────────────────── 사업자 ───────────────────────── */

#[tauri::command]
fn list_businesses(state: State<AppState>) -> Result<Vec<Business>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare("SELECT id, name, biz_no FROM businesses ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Business { id: r.get(0)?, name: r.get(1)?, biz_no: r.get(2)? })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn add_business(state: State<AppState>, name: String, biz_no: String) -> Result<i64, String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("사업자명을 입력해 주세요".into());
    }
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO businesses (name, biz_no) VALUES (?1, ?2)",
        params![name, biz_no.trim()],
    )
    .map_err(|e| e.to_string())?;
    Ok(db.last_insert_rowid())
}

#[tauri::command]
fn delete_business(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM businesses WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────────────────── 마켓 계정 ───────────────────────── */

#[tauri::command]
fn list_accounts(state: State<AppState>) -> Result<Vec<Account>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT a.id, a.business_id, b.name, a.market, a.label, a.connected, a.credentials
             FROM accounts a JOIN businesses b ON b.id = a.business_id
             ORDER BY b.id, a.id",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            let creds_json: String = r.get(6)?;
            Ok(Account {
                id: r.get(0)?,
                business_id: r.get(1)?,
                business_name: r.get(2)?,
                market: r.get(3)?,
                label: r.get(4)?,
                connected: r.get::<_, i64>(5)? != 0,
                credentials: serde_json::from_str(&creds_json).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn add_account(
    state: State<AppState>,
    business_id: i64,
    market: String,
    label: String,
) -> Result<i64, String> {
    if !["스마트스토어", "쿠팡"].contains(&market.as_str()) {
        return Err("지원하지 않는 마켓입니다 — 마켓연동은 스마트스토어·쿠팡만 지원합니다".into());
    }
    let label = label.trim().to_string();
    if label.is_empty() {
        return Err("계정 이름을 입력해 주세요".into());
    }
    let db = lock_db(&state)?;
    // 같은 사업자 안에 같은 마켓 계정 여러 개 허용 — 단, 이름(label)은 겹치지 않게
    let dup: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM accounts WHERE business_id = ?1 AND market = ?2 AND label = ?3",
            params![business_id, market, label],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if dup > 0 {
        return Err(format!(
            "이 사업자에 이미 '{} / {}' 계정이 있습니다. 다른 계정 이름을 사용해 주세요.",
            market, label
        ));
    }
    db.execute(
        "INSERT INTO accounts (business_id, market, label, connected) VALUES (?1, ?2, ?3, 0)",
        params![business_id, market, label],
    )
    .map_err(|e| e.to_string())?;
    Ok(db.last_insert_rowid())
}

#[tauri::command]
fn delete_account(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM accounts WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn save_credentials(
    state: State<AppState>,
    id: i64,
    credentials: HashMap<String, String>,
) -> Result<(), String> {
    let json = serde_json::to_string(&credentials).map_err(|e| e.to_string())?;
    let db = lock_db(&state)?;
    db.execute(
        "UPDATE accounts SET credentials = ?1 WHERE id = ?2",
        params![json, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 설정 화면의 마켓별 기본 할인율을 해당 마켓 모든 계정에 저장한다.
/// API 키·배송 설정 등 기존 credentials 필드는 그대로 보존한다.
#[tauri::command]
fn save_market_discount_rates(
    state: State<AppState>,
    naver_rate: f64,
    coupang_rate: f64,
) -> Result<String, String> {
    if !(0.0..100.0).contains(&naver_rate) || !(0.0..100.0).contains(&coupang_rate) {
        return Err("할인율은 0 이상 100 미만이어야 합니다".into());
    }
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare("SELECT id, market, credentials FROM accounts WHERE market IN ('스마트스토어','쿠팡')")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);
    let mut count = 0usize;
    for (id, market, raw) in rows {
        let mut creds: HashMap<String, String> = serde_json::from_str(&raw).unwrap_or_default();
        let rate = if market == "쿠팡" { coupang_rate } else { naver_rate };
        creds.insert("discount_rate".into(), format!("{}", rate));
        let json = serde_json::to_string(&creds).map_err(|e| e.to_string())?;
        db.execute("UPDATE accounts SET credentials=?1 WHERE id=?2", params![json, id])
            .map_err(|e| e.to_string())?;
        count += 1;
    }
    Ok(format!("마켓별 할인율을 {}개 계정에 저장했습니다", count))
}

#[tauri::command]
fn toggle_account(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute(
        "UPDATE accounts SET connected = 1 - connected WHERE id = ?1",
        params![id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────────────────── 주문 ───────────────────────── */

const ORDER_SELECT: &str =
    "SELECT o.id, o.account_id, o.order_no, o.product, o.qty, o.amount, o.buyer, o.status, o.date,
            o.receiver, o.phone, o.address, o.memo,
            a.market, a.label, b.id, b.name
     FROM orders o
     JOIN accounts a ON a.id = o.account_id
     JOIN businesses b ON b.id = a.business_id
     ORDER BY o.date DESC, o.id DESC";

#[tauri::command]
fn list_orders(state: State<AppState>) -> Result<Vec<OrderRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db.prepare(ORDER_SELECT).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(OrderRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                order_no: r.get(2)?,
                product: r.get(3)?,
                qty: r.get(4)?,
                amount: r.get(5)?,
                buyer: r.get(6)?,
                status: r.get(7)?,
                date: r.get(8)?,
                receiver: r.get(9)?,
                phone: r.get(10)?,
                address: r.get(11)?,
                memo: r.get(12)?,
                market: r.get(13)?,
                account_label: r.get(14)?,
                business_id: r.get(15)?,
                business_name: r.get(16)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn update_order_status(state: State<AppState>, id: i64, status: String) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute(
        "UPDATE orders SET status = ?1 WHERE id = ?2",
        params![status, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 주문 상태 변경을 실제 마켓 API로 수행하고 성공 시 로컬 상태도 갱신.
/// action: confirm(발주확인) / dispatch(발송처리: courier+tracking_no 필수) / cancel_approve(취소승인)
#[tauri::command]
async fn apply_order_status(
    state: State<'_, AppState>,
    id: i64,
    action: String,
    courier: String,
    tracking_no: String,
) -> Result<String, String> {
    // 1) 주문 + 계정 스냅샷 (락은 여기서만)
    let (order_no, cur_status, market, creds): (String, String, String, HashMap<String, String>) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT o.order_no, o.status, a.market, a.credentials
             FROM orders o JOIN accounts a ON a.id = o.account_id
             WHERE o.id = ?1",
            params![id],
            |r| {
                let creds_json: String = r.get(3)?;
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    serde_json::from_str(&creds_json).unwrap_or_default(),
                ))
            },
        )
        .map_err(|e| format!("주문을 찾을 수 없습니다: {}", e))?
    };

    // 2) 현재 상태에서 가능한 액션인지 검증 — 반품·교환은 마켓별 상태 명칭이 달라 포함 매칭
    let (expected_from, new_status, label) = match action.as_str() {
        "confirm" => ("신규주문", "배송준비", "발주확인"),
        "dispatch" => ("배송준비", "배송중", "발송처리"),
        "cancel_approve" => ("취소요청", "취소완료", "취소승인"),
        "return_approve" => ("반품", "반품완료", "반품승인"),
        "exchange_dispatch" => ("교환", "교환 재배송중", "교환 재배송"),
        a => return Err(format!("지원하지 않는 주문 액션: {}", a)),
    };
    let status_ok = if matches!(action.as_str(), "return_approve" | "exchange_dispatch") {
        cur_status.contains(expected_from)
    } else {
        cur_status == expected_from
    };
    if !status_ok {
        return Err(format!(
            "{}은(는) '{}' 상태에서만 가능합니다 (현재: {})",
            label, expected_from, cur_status
        ));
    }

    // 3) 마켓 API 호출 (락 없이)
    markets::order_action(&market, &creds, &action, &order_no, &courier, &tracking_no).await?;

    // 4) 성공 시 로컬 상태 갱신
    {
        let db = lock_db(&state)?;
        db.execute(
            "UPDATE orders SET status = ?1 WHERE id = ?2",
            params![new_status, id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(format!("{} 완료 — '{}' 상태로 변경되었습니다", label, new_status))
}

#[derive(Serialize)]
struct SettlementRowOut {
    id: i64,
    account_id: i64,
    account_label: String,
    market: String,
    business_name: String,
    business_id: i64,
    settle_no: String,
    order_no: String,
    product: String,
    sales_amount: i64,
    fee: i64,
    settle_amount: i64,
    status: String,
    settle_date: String,
}

#[tauri::command]
fn list_settlements(state: State<AppState>) -> Result<Vec<SettlementRowOut>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT s.id, s.account_id, a.label, a.market, b.name, b.id,
                    s.settle_no, s.order_no, s.product, s.sales_amount, s.fee, s.settle_amount,
                    s.status, s.settle_date
             FROM settlements s
             JOIN accounts a ON a.id = s.account_id
             JOIN businesses b ON b.id = a.business_id
             ORDER BY s.settle_date DESC, s.id DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(SettlementRowOut {
                id: r.get(0)?,
                account_id: r.get(1)?,
                account_label: r.get(2)?,
                market: r.get(3)?,
                business_name: r.get(4)?,
                business_id: r.get(5)?,
                settle_no: r.get(6)?,
                order_no: r.get(7)?,
                product: r.get(8)?,
                sales_amount: r.get(9)?,
                fee: r.get(10)?,
                settle_amount: r.get(11)?,
                status: r.get(12)?,
                settle_date: r.get(13)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 마켓 정산 내역을 공식 API로 조회해 settlements 테이블에 채운다.
/// 쿠팡: 매출내역(revenue-history) — recognitionDate 범위(최대 31일, YYYY-MM-DD).
/// account_ids가 주어지면 그 계정만 조회한다(선택 게이트).
#[tauri::command]
async fn fetch_settlements_api(
    state: State<'_, AppState>,
    account_ids: Option<Vec<i64>>,
    date_from: String,
    date_to: String,
) -> Result<serde_json::Value, String> {
    struct Target {
        id: i64,
        market: String,
        label: String,
        creds: HashMap<String, String>,
    }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT id, market, label, credentials FROM accounts
                 WHERE connected = 1 AND market IN ('쿠팡','스마트스토어')",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let creds_json: String = r.get(3)?;
                Ok(Target {
                    id: r.get(0)?,
                    market: r.get(1)?,
                    label: r.get(2)?,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    let targets: Vec<Target> = match &account_ids {
        Some(ids) if !ids.is_empty() => {
            targets.into_iter().filter(|t| ids.contains(&t.id)).collect()
        }
        _ => targets,
    };
    if targets.is_empty() {
        return Err("연동 중인 쿠팡·스마트스토어 계정이 없습니다.".into());
    }
    let mut results: Vec<serde_json::Value> = Vec::new();
    let (mut total_added, mut sum_sales, mut sum_fee, mut sum_settle) = (0usize, 0i64, 0i64, 0i64);
    for t in &targets {
        let fetched: Result<Vec<serde_json::Value>, String> = match t.market.as_str() {
            "쿠팡" => markets::coupang::revenue_history(&t.creds, &date_from, &date_to).await,
            "스마트스토어" => {
                Err("네이버 정산 API 연동 예정 — 현재는 정산 엑셀 가져오기를 사용하세요".into())
            }
            _ => continue,
        };
        match fetched {
            Ok(rows) => {
                let mut added = 0usize;
                let db = lock_db(&state)?;
                for row in &rows {
                    let sales = row["sales_amount"].as_i64().unwrap_or(0);
                    let fee = row["fee"].as_i64().unwrap_or(0);
                    let settle = row["settle_amount"].as_i64().unwrap_or(0);
                    sum_sales += sales;
                    sum_fee += fee;
                    sum_settle += settle;
                    let n = db
                        .execute(
                            "INSERT OR IGNORE INTO settlements
                             (account_id, settle_no, order_no, product, sales_amount, fee, settle_amount, status, settle_date)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                            params![
                                t.id,
                                row["settle_no"].as_str().unwrap_or(""),
                                row["order_no"].as_str().unwrap_or(""),
                                row["product"].as_str().unwrap_or(""),
                                sales, fee, settle,
                                row["status"].as_str().unwrap_or(""),
                                row["settle_date"].as_str().unwrap_or("")
                            ],
                        )
                        .unwrap_or(0);
                    added += n;
                }
                total_added += added;
                results.push(serde_json::json!({
                    "market": t.market, "label": t.label,
                    "fetched": rows.len(), "added": added, "error": null
                }));
            }
            Err(e) => results.push(serde_json::json!({
                "market": t.market, "label": t.label, "fetched": 0, "added": 0, "error": e
            })),
        }
    }
    Ok(serde_json::json!({
        "results": results,
        "total_added": total_added,
        "sum_sales": sum_sales,
        "sum_fee": sum_fee,
        "sum_settle": sum_settle
    }))
}

/// 쿠팡 월별 지급내역(정산 요약) — revenueRecognitionYearMonth = "YYYY-MM".
#[tauri::command]
async fn coupang_settlement_summary(
    state: State<'_, AppState>,
    account_id: i64,
    year_month: String,
) -> Result<serde_json::Value, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let raw: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '쿠팡'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "쿠팡 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&raw).unwrap_or_default()
    };
    markets::coupang::settlement_summary(&creds, &year_month).await
}

/// 쿠팡 판매자 주문취소(품절/오류) — ⚠️ 고객 환불 발생. 특정 주문·옵션·수량을 명시적으로 받는다.
#[tauri::command]
async fn coupang_cancel_order(
    state: State<'_, AppState>,
    account_id: i64,
    order_id: i64,
    vendor_item_ids: Vec<i64>,
    receipt_counts: Vec<i64>,
    middle_code: String,
) -> Result<String, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let raw: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '쿠팡'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "쿠팡 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&raw).unwrap_or_default()
    };
    markets::coupang::cancel_order(&creds, order_id, vendor_item_ids, receipt_counts, &middle_code).await
}

/// 네이버 반품 택배사 목록(읽기) — 반품 수거 택배사 선택용.
#[tauri::command]
async fn naver_return_carriers(
    state: State<'_, AppState>,
    account_id: i64,
) -> Result<Vec<serde_json::Value>, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let raw: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '스마트스토어'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "스마트스토어 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&raw).unwrap_or_default()
    };
    markets::naver::return_delivery_companies(&creds).await
}

/// 네이버 임의 GET 프로브 — 정산 등 미확정 엔드포인트 스키마 라이브 발견용.
#[tauri::command]
async fn naver_get_probe(
    state: State<'_, AppState>,
    account_id: i64,
    path: String,
    query: String,
) -> Result<serde_json::Value, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let raw: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '스마트스토어'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "스마트스토어 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&raw).unwrap_or_default()
    };
    markets::naver::get_probe(&creds, &path, &query).await
}

/// 쿠팡 반품/취소 요청 목록 조회(읽기) — cancel_type: "RETURN" | "CANCEL".
#[tauri::command]
async fn fetch_return_cancel_requests(
    state: State<'_, AppState>,
    account_id: i64,
    date_from: String,
    date_to: String,
    cancel_type: String,
) -> Result<Vec<serde_json::Value>, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let raw: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '쿠팡'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "쿠팡 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&raw).unwrap_or_default()
    };
    markets::coupang::return_cancel_requests(&creds, &date_from, &date_to, &cancel_type).await
}

/* ───────────────────────── 상품 ───────────────────────── */

#[tauri::command]
fn list_products(state: State<AppState>) -> Result<Vec<ProductRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT p.id, p.account_id, p.name, p.sku, p.price, p.stock, p.status,
                    p.image_url, p.detail_html, p.options, p.registration, p.detail_fetched,
                    a.market, a.label, b.id, b.name,
                    COALESCE((SELECT SUM(o.qty) FROM orders o
                              WHERE o.account_id = p.account_id AND o.product = p.name
                                AND o.status NOT IN ('취소요청','취소완료')), 0)
             FROM products p
             JOIN accounts a ON a.id = p.account_id
             JOIN businesses b ON b.id = a.business_id
             ORDER BY p.id DESC",
        )
        .map_err(|e| e.to_string())?;
    // 손상 내성: 텍스트 컬럼을 바이트로 읽어 손실 없이 변환 — 한 행이 깨져도 목록 전체가 죽지 않는다.
    let lossy = |r: &rusqlite::Row, i: usize| -> String {
        match r.get::<_, Vec<u8>>(i) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => r.get::<_, String>(i).unwrap_or_default(),
        }
    };
    let rows = stmt
        .query_map([], |r| {
            Ok(ProductRow {
                id: r.get(0).unwrap_or_default(),
                account_id: r.get(1).unwrap_or_default(),
                name: lossy(r, 2),
                sku: lossy(r, 3),
                price: r.get(4).unwrap_or_default(),
                stock: r.get(5).unwrap_or_default(),
                status: lossy(r, 6),
                image_url: lossy(r, 7),
                detail_html: lossy(r, 8),
                options: parse_options(&lossy(r, 9)),
                registration: parse_registration(&lossy(r, 10)),
                detail_fetched: r.get::<_, i64>(11).unwrap_or_default() != 0,
                market: lossy(r, 12),
                account_label: lossy(r, 13),
                business_id: r.get(14).unwrap_or_default(),
                business_name: lossy(r, 15),
                sold: r.get(16).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?
        // 예상 못 한 행 오류가 나도 그 행만 건너뛰고 나머지는 모두 반환한다.
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    Ok(rows)
}

#[tauri::command]
fn add_product(
    state: State<AppState>,
    account_id: i64,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    image_url: Option<String>,
    detail_html: Option<String>,
    options_json: Option<String>,
    registration_json: Option<String>,
) -> Result<i64, String> {
    let name = name.trim().to_string();
    let sku = sku.trim().to_string();
    if name.is_empty() || sku.is_empty() {
        return Err("상품명과 SKU를 입력해 주세요".into());
    }
    let image_url = image_url.unwrap_or_default().trim().to_string();
    let detail_html = detail_html.unwrap_or_default();
    let options = parse_options(&options_json.unwrap_or_default());
    let options_str = serde_json::to_string(&options).map_err(|e| e.to_string())?;
    let registration = parse_registration(&registration_json.unwrap_or_default());
    let registration_str = serde_json::to_string(&registration).map_err(|e| e.to_string())?;
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO products (account_id, name, sku, price, stock, status, image_url, detail_html, options, registration)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![account_id, name, sku, price, stock, stock_status(stock), image_url, detail_html, options_str, registration_str],
    )
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("UNIQUE") {
            "이 계정에 같은 SKU 상품이 이미 있습니다".to_string()
        } else {
            msg
        }
    })?;
    Ok(db.last_insert_rowid())
}

/// 상품을 다른 계정(사업자/마켓)으로 이동 또는 복사
#[tauri::command]
fn move_product(
    state: State<AppState>,
    id: i64,
    target_account_id: i64,
    copy: bool,
) -> Result<(), String> {
    let db = lock_db(&state)?;
    let friendly = |e: rusqlite::Error| {
        let msg = e.to_string();
        if msg.contains("UNIQUE") {
            "대상 계정에 같은 SKU 상품이 이미 있습니다".to_string()
        } else {
            msg
        }
    };
    if copy {
        db.execute(
            "INSERT INTO products (account_id, name, sku, price, stock, status, image_url, detail_html, options, registration)
             SELECT ?1, name, sku, price, stock, status, image_url, detail_html, options, registration
             FROM products WHERE id = ?2",
            params![target_account_id, id],
        )
        .map_err(friendly)?;
    } else {
        db.execute(
            "UPDATE products SET account_id = ?1 WHERE id = ?2",
            params![target_account_id, id],
        )
        .map_err(friendly)?;
    }
    Ok(())
}

/// 상품 상세관리: 상품명·SKU·가격·재고·썸네일·상세페이지 HTML·옵션 일괄 수정
#[tauri::command]
fn update_product(
    state: State<AppState>,
    id: i64,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    image_url: String,
    detail_html: String,
    options_json: String,
    registration_json: String,
) -> Result<(), String> {
    let name = name.trim().to_string();
    let sku = sku.trim().to_string();
    if name.is_empty() || sku.is_empty() {
        return Err("상품명과 SKU는 비울 수 없습니다".into());
    }
    // 옵션 JSON 검증 + 정규화
    let options = parse_options(&options_json);
    let options_str = serde_json::to_string(&options).map_err(|e| e.to_string())?;
    let db = lock_db(&state)?;
    let existing_registration: String = db
        .query_row("SELECT registration FROM products WHERE id=?1", params![id], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let registration = merge_registration(&existing_registration, &registration_json);
    let registration_str = serde_json::to_string(&registration).map_err(|e| e.to_string())?;
    db.execute(
        "UPDATE products
         SET name = ?1, sku = ?2, price = ?3, stock = ?4, status = ?5,
             image_url = ?6, detail_html = ?7, options = ?8, registration = ?9
         WHERE id = ?10",
        params![
            name,
            sku,
            price,
            stock,
            stock_status(stock),
            image_url.trim(),
            detail_html,
            options_str,
            registration_str,
            id
        ],
    )
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("UNIQUE") {
            "이 계정에 같은 SKU 상품이 이미 있습니다".to_string()
        } else {
            msg
        }
    })?;
    Ok(())
}

#[tauri::command]
fn update_stock(state: State<AppState>, id: i64, stock: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute(
        "UPDATE products SET stock = ?1, status = ?2 WHERE id = ?3",
        params![stock, stock_status(stock), id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────────────────── 연동: 테스트 / 주문수집 ───────────────────────── */

#[tauri::command]
async fn test_connection(state: State<'_, AppState>, id: i64) -> Result<String, String> {
    let (market, creds) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds)
    };
    markets::test_connection(&market, &creds).await
}

#[derive(Serialize)]
struct CollectResult {
    account_id: i64,
    business_name: String,
    market: String,
    label: String,
    fetched: usize,
    added: usize,
    error: Option<String>,
}

#[derive(Serialize)]
struct CollectSummary {
    total_added: usize,
    results: Vec<CollectResult>,
    /// 판매 재고 연동 결과 메시지 (신규 주문 → 원본 재고 차감 → 타 마켓 반영)
    #[serde(default)]
    stock_sync: Vec<String>,
}

#[tauri::command]
async fn collect_orders(state: State<'_, AppState>) -> Result<CollectSummary, String> {
    // 1) 연동 중인 계정 + 자격증명 스냅샷 (락은 여기서만)
    struct Target {
        id: i64,
        business_name: String,
        market: String,
        label: String,
        creds: HashMap<String, String>,
    }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT a.id, b.name, a.market, a.label, a.credentials
                 FROM accounts a JOIN businesses b ON b.id = a.business_id
                 WHERE a.connected = 1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let creds_json: String = r.get(4)?;
                Ok(Target {
                    id: r.get(0)?,
                    business_name: r.get(1)?,
                    market: r.get(2)?,
                    label: r.get(3)?,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };

    if targets.is_empty() {
        return Err("연동 중인 계정이 없습니다. 마켓연동에서 계정을 연동해 주세요.".into());
    }

    // 2) 네트워크 수집 (락 없이)
    let mut fetched_per_target: Vec<(usize, Result<Vec<markets::FetchedOrder>, String>)> =
        Vec::new();
    for (idx, t) in targets.iter().enumerate() {
        let res = markets::fetch_orders(&t.market, &t.creds).await;
        fetched_per_target.push((idx, res));
    }

    // 3) DB 반영 (중복 주문번호는 무시)
    let mut results = Vec::new();
    let mut total_added = 0usize;
    // (계정ID, 주문번호, 상품명, 수량) — 신규 판매분 재고 연동 대기열
    let mut pending_sales: Vec<(i64, String, String, i64)> = Vec::new();
    {
        let db = lock_db(&state)?;
        for (idx, res) in fetched_per_target {
            let t = &targets[idx];
            match res {
                Ok(orders) => {
                    let fetched = orders.len();
                    let mut added = 0usize;
                    for o in orders {
                        let n = db
                            .execute(
                                "INSERT OR IGNORE INTO orders
                                 (account_id, order_no, product, qty, amount, buyer, status, date,
                                  receiver, phone, address, memo)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                                params![
                                    t.id, o.order_no, o.product, o.qty, o.amount, o.buyer,
                                    o.status, o.date, o.receiver, o.phone, o.address, o.memo
                                ],
                            )
                            .map_err(|e| e.to_string())?;
                        // 신규 판매 주문 → 재고 연동 대상 (취소류 제외, 멱등 마킹은 연동 시)
                        if n == 1 && !o.status.contains("취소") && o.qty > 0 {
                            pending_sales.push((t.id, o.order_no.clone(), o.product.clone(), o.qty));
                        }
                        added += n;
                    }
                    total_added += added;
                    results.push(CollectResult {
                        account_id: t.id,
                        business_name: t.business_name.clone(),
                        market: t.market.clone(),
                        label: t.label.clone(),
                        fetched,
                        added,
                        error: None,
                    });
                }
                Err(e) => results.push(CollectResult {
                    account_id: t.id,
                    business_name: t.business_name.clone(),
                    market: t.market.clone(),
                    label: t.label.clone(),
                    fetched: 0,
                    added: 0,
                    error: Some(e),
                }),
            }
        }
    }

    // 4) 판매 재고 연동 — 신규 주문만큼 원본상품 재고 차감 후 연결된 다른 마켓에 반영 (로컬 기준).
    //    이미 연동한 주문은 stock_synced로 멱등 처리, 비정상 대량 유입은 자동 차감을 건너뛴다.
    let mut stock_sync: Vec<String> = Vec::new();
    if pending_sales.len() > 30 {
        stock_sync.push(format!(
            "⚠ 신규 주문 {}건 대량 유입 — 자동 재고 차감을 건너뜁니다 (원본상품에서 재고를 직접 확인하세요)",
            pending_sales.len()
        ));
    } else {
        for (sale_acc, order_no, product, qty) in pending_sales {
            // 원본 매칭 + 차감 + 멱등 마킹 (락 구간 최소화)
            struct OtherTarget {
                account_id: i64,
                market: String,
                label: String,
                op_sku: String,
                creds: HashMap<String, String>,
            }
            let deducted: Option<(String, i64, Vec<OtherTarget>)> = {
                let db = match lock_db(&state) {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                // 이미 연동한 주문이면 스킵
                let synced: i64 = db
                    .query_row(
                        "SELECT stock_synced FROM orders WHERE account_id = ?1 AND order_no = ?2",
                        params![sale_acc, order_no],
                        |r| r.get(0),
                    )
                    .unwrap_or(1);
                if synced != 0 {
                    None
                } else {
                    let hit: Option<(i64, String)> = db
                        .query_row(
                            "SELECT mp.id, mp.name FROM master_uploads u
                             JOIN master_products mp ON mp.id = u.master_id
                             LEFT JOIN products p ON p.account_id = u.account_id AND p.sku = u.market_sku
                             WHERE u.account_id = ?1 AND u.uploaded_at != ''
                               AND (mp.name = ?2 OR p.name = ?2 OR ?2 LIKE '%' || mp.name || '%')
                             ORDER BY CASE WHEN mp.name = ?2 THEN 0 WHEN p.name = ?2 THEN 1 ELSE 2 END
                             LIMIT 1",
                            params![sale_acc, product],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .ok();
                    match hit {
                        None => {
                            stock_sync.push(format!("⚠ 주문 {} 상품 매칭 실패: {} — 재고 동기화 대기", order_no, product));
                            None
                        }
                        Some((mid, mname)) => {
                            let _ = db.execute(
                                "UPDATE master_products SET stock = MAX(stock - ?1, 0) WHERE id = ?2",
                                params![qty, mid],
                            );
                            let new_stock: i64 = db.query_row(
                                "SELECT stock FROM master_products WHERE id = ?1", params![mid], |r| r.get(0),
                            ).unwrap_or(0);
                            let _ = db.execute(
                                "UPDATE products SET stock = ?1,
                                     status = CASE WHEN ?1 = 0 THEN '품절' WHEN ?1 <= 20 THEN '품절임박' ELSE '판매중' END
                                 WHERE (account_id, sku) IN
                                       (SELECT account_id, market_sku FROM master_uploads WHERE master_id = ?2 AND uploaded_at != '')",
                                params![new_stock, mid],
                            );
                            let mut others = Vec::new();
                            if let Ok(mut stmt) = db.prepare(
                                "SELECT a.market, a.label, u.market_sku, u.item_code, a.credentials,
                                        COALESCE((SELECT p.origin_no FROM products p
                                                  WHERE p.account_id=u.account_id AND p.sku=u.market_sku), ''),
                                        u.account_id
                                 FROM master_uploads u JOIN accounts a ON a.id = u.account_id
                                 WHERE u.master_id = ?1 AND u.uploaded_at != '' AND a.connected = 1",
                            ) {
                                if let Ok(rows) = stmt.query_map(params![mid], |r| {
                                    let market: String = r.get(0)?;
                                    let market_sku: String = r.get(2)?;
                                    let item_code: String = r.get(3)?;
                                    let creds_json: String = r.get(4)?;
                                    let origin_no: String = r.get(5)?;
                                    let account_id: i64 = r.get(6)?;
                                    let op_sku = if market == "쿠팡" && !item_code.trim().is_empty() {
                                        format!("vi-{}", item_code.trim())
                                    } else if market == "쿠팡" && !origin_no.trim().is_empty() {
                                        format!("sp-{}", origin_no.trim())
                                    } else if market == "스마트스토어" && !origin_no.trim().is_empty() {
                                        format!("op-{}", origin_no.trim())
                                    } else { market_sku };
                                    Ok(OtherTarget { account_id, market, label: r.get(1)?, op_sku,
                                        creds: serde_json::from_str(&creds_json).unwrap_or_default() })
                                }) {
                                    others.extend(rows.flatten());
                                }
                            }
                            let _ = db.execute(
                                "UPDATE orders SET stock_synced = 1 WHERE account_id = ?1 AND order_no = ?2",
                                params![sale_acc, order_no],
                            );
                            Some((mname, new_stock, others))
                        }
                    }
                }
            };
            let Some((mname, new_stock, others)) = deducted else { continue };
            let mut parts = vec![format!("🛒 \"{}\" {}개 판매 → 원본 재고 {}개", mname, qty, new_stock)];
            for other in others {
                if other.account_id == sale_acc {
                    /* 판매한 마켓 자신 — 마켓은 주문 접수 시 자체 차감하므로 새 값과 다를 때만 보정 */
                    let live = match other.market.as_str() {
                        "쿠팡" => markets::coupang::inventory_snapshot(&other.creds, &other.op_sku).await.ok(),
                        "스마트스토어" => markets::naver::inventory_snapshot(&other.creds, &other.op_sku).await.ok(),
                        _ => None,
                    };
                    let live_stock = live.and_then(|d| d["stock"].as_i64());
                    match live_stock {
                        Some(s) if s == new_stock => parts.push(format!("{}({}) 판매처(이미 차감됨)", other.market, other.label)),
                        Some(s) => {
                            match markets::push_stock(&other.market, &other.creds, &other.op_sku, new_stock).await {
                                Ok(_) => parts.push(format!("{}({}) 판매처 보정 {}→{}", other.market, other.label, s, new_stock)),
                                Err(e) => parts.push(format!("{}({}) 판매처 보정 실패: {}", other.market, other.label, e)),
                            }
                        }
                        None => parts.push(format!("{}({}) 판매처(확인 불가 — 마켓 자체 차감)", other.market, other.label)),
                    }
                    continue;
                }
                match markets::push_stock(&other.market, &other.creds, &other.op_sku, new_stock).await {
                    Ok(_) => parts.push(format!("{}({}) 재고 반영", other.market, other.label)),
                    Err(e) => parts.push(format!("{}({}) 반영 실패: {}", other.market, other.label, e)),
                }
            }
            stock_sync.push(parts.join(" · "));
        }
    }

    Ok(CollectSummary { total_added, results, stock_sync })
}

/* ───────────────────────── 연동: 상품수집 ───────────────────────── */

#[derive(Serialize)]
struct ProductCollectResult {
    account_id: i64,
    business_name: String,
    market: String,
    label: String,
    fetched: usize,
    added: usize,
    updated: usize,
    error: Option<String>,
}

#[derive(Serialize)]
struct ProductCollectSummary {
    total_added: usize,
    total_updated: usize,
    results: Vec<ProductCollectResult>,
    /// 원본상품으로 자동 가져온 신규 개수 (기존 원본은 덮지 않음 — 로컬 기준)
    #[serde(default)]
    imported_masters: usize,
    /// 원본 ↔ 마켓상품 자동 연결 개수 (같은 SKU 기준)
    #[serde(default)]
    linked: usize,
}



#[tauri::command]
async fn collect_products(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    account_ids: Option<Vec<i64>>,
) -> Result<ProductCollectSummary, String> {
    struct Target {
        id: i64,
        business_name: String,
        market: String,
        label: String,
        creds: HashMap<String, String>,
        skus: Vec<String>,
    }
    // 1) 연동 중인 계정 + 보유 SKU 스냅샷 (락은 여기서만)
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT a.id, b.name, a.market, a.label, a.credentials
                 FROM accounts a JOIN businesses b ON b.id = a.business_id
                 WHERE a.connected = 1 AND a.market IN ('쿠팡', '스마트스토어')"
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([], |r| {
                let creds_json: String = r.get(4)?;
                Ok(Target {
                    id: r.get(0)?,
                    business_name: r.get(1)?,
                    market: r.get(2)?,
                    label: r.get(3)?,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                    skus: Vec::new(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        for t in rows.iter_mut() {
            let mut sku_stmt = db
                .prepare("SELECT sku FROM products WHERE account_id = ?1 ORDER BY id")
                .map_err(|e| e.to_string())?;
            t.skus = sku_stmt
                .query_map(params![t.id], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
        }
        rows
    };
    // 선택 조회 — account_ids가 주어지면 그 계정만 조회한다.
    let targets: Vec<Target> = match &account_ids {
        Some(ids) if !ids.is_empty() => targets.into_iter().filter(|t| ids.contains(&t.id)).collect(),
        _ => targets,
    };
    if targets.is_empty() {
        return Err("연동 중인 쿠팡·스마트스토어 계정이 없습니다. 연동마켓에서 계정을 연결해 주세요.".into());
    }

    // 2) 네트워크 수집 (락 없이)
    let emit_progress = |market: &str, label: &str, phase: &str, done: usize, total: usize| {
        let _ = app.emit(
            "collect-progress",
            serde_json::json!({
                "market": market, "label": label, "phase": phase,
                "done": done, "total": total
            }),
        );
    };
    let mut fetched_per_target: Vec<(usize, Result<Vec<markets::FetchedProduct>, String>)> =
        Vec::new();
    for (idx, t) in targets.iter().enumerate() {
        emit_progress(&t.market, &t.label, "목록 수집 중", 0, 0);
        let res = markets::fetch_products(&t.market, &t.creds, &t.skus).await;
        fetched_per_target.push((idx, res));
    }

    // 3) DB 반영: (계정, SKU) 기준 upsert
    let mut results = Vec::new();
    let (mut total_added, mut total_updated) = (0usize, 0usize);
    {
        let db = lock_db(&state)?;
        for (idx, res) in fetched_per_target {
            let t = &targets[idx];
            match res {
                Ok(products) => {
                    let fetched = products.len();
                    let (mut added, mut updated) = (0usize, 0usize);
                    for p in products {
                        let exists: bool = db
                            .query_row(
                                "SELECT 1 FROM products WHERE account_id = ?1 AND sku = ?2",
                                params![t.id, p.sku],
                                |_| Ok(true),
                            )
                            .unwrap_or(false);
                        let images_json = serde_json::to_string(&p.images)
                            .unwrap_or_else(|_| "[]".into());
                        let mut registration_value = parse_registration(&p.registration_json);
                        fill_linked_categories(&db, &mut registration_value);
                        fill_cross_market_defaults(&mut registration_value, &t.market, &p.name, p.price);
                        let registration_json = registration_value.to_string();
                        db.execute(
                            "INSERT INTO products
                                 (account_id, name, sku, price, stock, status, image_url,
                                  detail_html, options, images, registration, origin_no, detail_fetched)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)
                             ON CONFLICT(account_id, sku) DO UPDATE SET
                                 name = excluded.name,
                                 price = CASE WHEN excluded.price > 0 THEN excluded.price ELSE products.price END,
                                 stock = CASE WHEN excluded.stock > 0 OR products.detail_fetched = 0 THEN excluded.stock ELSE products.stock END,
                                 status = excluded.status,
                                 image_url = CASE WHEN excluded.image_url != '' THEN excluded.image_url ELSE products.image_url END,
                                 detail_html = CASE WHEN excluded.detail_html != '' THEN excluded.detail_html ELSE products.detail_html END,
                                 options = CASE WHEN excluded.options != '{}' THEN excluded.options ELSE products.options END,
                                 images = CASE WHEN excluded.images != '[]' THEN excluded.images ELSE products.images END,
                                 registration = CASE WHEN excluded.registration != '{}'
                                                     THEN json_patch(products.registration, excluded.registration)
                                                     ELSE products.registration END,
                                 origin_no = CASE WHEN excluded.origin_no != '' THEN excluded.origin_no ELSE products.origin_no END",
                            params![
                                t.id, p.name, p.sku, p.price, p.stock, p.status, p.image_url,
                                p.detail_html,
                                if p.options_json.is_empty() { "{}" } else { &p.options_json },
                                images_json,
                                if registration_json == "{}" { "{}" } else { &registration_json },
                                p.origin_no
                            ],
                        )
                        .map_err(|e| e.to_string())?;
                        if exists {
                            updated += 1;
                        } else {
                            added += 1;
                        }
                    }
                    total_added += added;
                    total_updated += updated;
                    results.push(ProductCollectResult {
                        account_id: t.id,
                        business_name: t.business_name.clone(),
                        market: t.market.clone(),
                        label: t.label.clone(),
                        fetched,
                        added,
                        updated,
                        error: None,
                    });
                }
                Err(e) => results.push(ProductCollectResult {
                    account_id: t.id,
                    business_name: t.business_name.clone(),
                    market: t.market.clone(),
                    label: t.label.clone(),
                    fetched: 0,
                    added: 0,
                    updated: 0,
                    error: Some(e),
                }),
            }
        }
    }

    // 수집은 마켓상품(products)만 채운다 — 원본상품 생성은 사용자가 마켓상품 탭에서
    // 선택해 [원본으로 가져오기]로 진행한다(import_products_to_masters). 자동 전량 생성하지 않는다.
    Ok(ProductCollectSummary {
        total_added,
        total_updated,
        results,
        imported_masters: 0,
        linked: 0,
    })
}

#[derive(Serialize)]
struct ProductDetailCollectResult {
    product_id: i64,
    ok: bool,
    message: String,
}

/// 검색·필터 후 사용자가 고른 마켓상품만 상세 API로 보강한다.
#[tauri::command]
async fn collect_product_details(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    product_ids: Vec<i64>,
) -> Result<Vec<ProductDetailCollectResult>, String> {
    if product_ids.is_empty() {
        return Err("상세 조회할 상품을 선택하세요".into());
    }
    if product_ids.len() > 100 {
        return Err("상세 조회는 한 번에 100개까지 선택할 수 있습니다".into());
    }
    struct Target {
        product_id: i64,
        account_id: i64,
        market: String,
        label: String,
        sku: String,
        origin_no: String,
        creds: HashMap<String, String>,
    }
    let targets = {
        let db = lock_db(&state)?;
        let mut out = Vec::new();
        for product_id in product_ids {
            let row = db.query_row(
                "SELECT p.id, p.account_id, a.market, a.label, p.sku, p.origin_no, a.credentials
                 FROM products p JOIN accounts a ON a.id=p.account_id
                 WHERE p.id=?1 AND a.connected=1 AND a.market IN ('쿠팡','스마트스토어')",
                params![product_id],
                |r| {
                    let raw: String = r.get(6)?;
                    Ok(Target {
                        product_id: r.get(0)?, account_id: r.get(1)?, market: r.get(2)?,
                        label: r.get(3)?, sku: r.get(4)?, origin_no: r.get(5)?,
                        creds: serde_json::from_str(&raw).unwrap_or_default(),
                    })
                },
            );
            match row {
                Ok(target) => out.push(target),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        out
    };
    if targets.is_empty() {
        return Err("선택 상품의 연동 계정 또는 상세 조회 키를 찾을 수 없습니다".into());
    }
    let total = targets.len();
    let mut results = Vec::with_capacity(total);
    let mut cache: HashMap<(i64, String), markets::ProductDetail> = HashMap::new();
    for (done, target) in targets.into_iter().enumerate() {
        let key = if target.origin_no.trim().is_empty() { target.sku.clone() } else { target.origin_no.clone() };
        let cache_key = (target.account_id, key.clone());
        let fetched = if let Some(detail) = cache.get(&cache_key) {
            Ok(detail.clone())
        } else {
            markets::fetch_product_detail(&target.market, &target.creds, &key).await.map(|detail| {
                cache.insert(cache_key, detail.clone());
                detail
            })
        };
        match fetched {
            Ok(detail) => {
                let images = serde_json::to_string(&detail.images).unwrap_or_else(|_| "[]".into());
                let options = if detail.options_json.is_empty() { "{}" } else { detail.options_json.as_str() };
                let registration = serde_json::Value::Object(detail.registration).to_string();
                let db = lock_db(&state)?;
                db.execute(
                    "UPDATE products SET
                         price=COALESCE(?1, price), stock=COALESCE(?2, stock),
                         status=CASE WHEN COALESCE(?2, stock)=0 THEN '품절'
                                     WHEN COALESCE(?2, stock)<=20 THEN '품절임박' ELSE '판매중' END,
                         image_url=CASE WHEN ?3!='' THEN ?3 ELSE image_url END,
                         detail_html=CASE WHEN ?4!='' THEN ?4 ELSE detail_html END,
                         images=CASE WHEN ?5!='[]' THEN ?5 ELSE images END,
                         options=CASE WHEN ?6!='{}' THEN ?6 ELSE options END,
                         registration=CASE WHEN ?7!='{}' THEN json_patch(registration, ?7) ELSE registration END,
                         detail_fetched=1
                     WHERE id=?8",
                    params![detail.price, detail.stock, detail.image_url, detail.detail_html,
                            images, options, registration, target.product_id],
                ).map_err(|e| e.to_string())?;
                results.push(ProductDetailCollectResult { product_id: target.product_id, ok: true, message: "상세 조회 완료".into() });
            }
            Err(error) => results.push(ProductDetailCollectResult { product_id: target.product_id, ok: false, message: error }),
        }
        let _ = app.emit("collect-progress", serde_json::json!({
            "market": target.market, "label": target.label, "phase": "선택 상세 조회 중",
            "done": done + 1, "total": total
        }));
        tokio::time::sleep(std::time::Duration::from_millis(280)).await;
    }
    Ok(results)
}

#[tauri::command]
async fn refresh_master_from_markets(
    state: State<'_, AppState>,
    master_id: i64,
    market: Option<String>,
    account_id: Option<i64>,
) -> Result<Vec<serde_json::Value>, String> {
    struct Target {
        account_id: i64,
        market: String,
        label: String,
        market_sku: String,
        creds: HashMap<String, String>,
    }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db.prepare(
            "SELECT a.id, a.market, a.label, u.market_sku, a.credentials
             FROM master_uploads u JOIN accounts a ON a.id = u.account_id
             WHERE u.master_id = ?1 AND u.uploaded_at != '' AND a.connected = 1
               AND (?2 = '' OR a.market = ?2)
               AND (?3 = 0 OR a.id = ?3)",
        ).map_err(|e| e.to_string())?;
        let market_filter = market.as_deref().unwrap_or("");
        let account_filter = account_id.unwrap_or(0);
        let rows = stmt.query_map(params![master_id, market_filter, account_filter], |r| {
            let raw: String = r.get(4)?;
            Ok(Target {
                account_id: r.get(0)?, market: r.get(1)?, label: r.get(2)?, market_sku: r.get(3)?,
                creds: serde_json::from_str(&raw).unwrap_or_default(),
            })
        }).map_err(|e| e.to_string())?
          .collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        rows
    };
    if targets.is_empty() {
        let label = market.as_deref().unwrap_or("네이버·쿠팡");
        return Err(format!("이 원본상품에 연결된 {} 계정이 없습니다. 먼저 해당 마켓에 배포하거나 연결해 주세요", label));
    }

    let mut results = Vec::new();
    for target in targets {
        let run: Result<markets::FetchedProduct, String> = async {
            let products = markets::fetch_products(&target.market, &target.creds, &[]).await?;
            let mut product = products.into_iter()
                .find(|p| p.sku == target.market_sku)
                .ok_or_else(|| format!("마켓에서 SKU {} 상품을 찾지 못했습니다", target.market_sku))?;
            if target.market == "스마트스토어" && !product.origin_no.is_empty() {
                let detail = markets::fetch_product_detail(&target.market, &target.creds, &product.origin_no).await?;
                product.detail_html = detail.detail_html;
                product.images = detail.images;
                product.options_json = detail.options_json;
                if product.image_url.is_empty() { product.image_url = detail.image_url; }
                product.registration_json = serde_json::Value::Object(detail.registration).to_string();
            }
            Ok(product)
        }.await;
        match run {
            Ok(product) => {
                let images = serde_json::to_string(&product.images).unwrap_or_else(|_| "[]".into());
                let options = if product.options_json.is_empty() { "{}" } else { &product.options_json };
                let db = lock_db(&state)?;
                let mut registration_value = parse_registration(&product.registration_json);
                fill_linked_categories(&db, &mut registration_value);
                fill_cross_market_defaults(&mut registration_value, &target.market, &product.name, product.price);
                let registration = registration_value.to_string();
                db.execute(
                    "UPDATE products SET name=?1, price=?2, stock=?3, status=?4,
                         image_url=CASE WHEN ?5 != '' THEN ?5 ELSE image_url END,
                         detail_html=CASE WHEN ?6 != '' THEN ?6 ELSE detail_html END,
                         options=CASE WHEN ?7 != '{}' THEN ?7 ELSE options END,
                         images=CASE WHEN ?8 != '[]' THEN ?8 ELSE images END,
                         registration=CASE WHEN ?9 != '{}' THEN json_patch(registration, ?9) ELSE registration END,
                         origin_no=CASE WHEN ?10 != '' THEN ?10 ELSE origin_no END
                     WHERE account_id=?11 AND sku=?12",
                    params![product.name, product.price, product.stock, product.status, product.image_url,
                            product.detail_html, options, images, registration, product.origin_no,
                            target.account_id, target.market_sku],
                ).map_err(|e| e.to_string())?;
                if target.market == "스마트스토어" {
                    let _ = db.execute(
                        "UPDATE master_uploads SET item_code=?1 WHERE master_id=?2 AND account_id=?3 AND ?1 != ''",
                        params![product.origin_no, master_id, target.account_id],
                    );
                }
                drop(db);
                let message = format!("{} 상품 정보 재수집 완료", target.market);
                save_market_message(&state, master_id, target.account_id, "refresh", &message);
                results.push(serde_json::json!({"market":target.market,"label":target.label,"ok":true,"message":message}));
            }
            Err(error) => {
                save_market_message(&state, master_id, target.account_id, "refresh", &error);
                results.push(serde_json::json!({"market":target.market,"label":target.label,"ok":false,"error":error}));
            }
        }
    }
    Ok(results)
}

/* ───────────────────────── CS 문의 수집·답변 ───────────────────────── */

/// 마켓 CS 문의 수집 — 스마트스토어 고객문의 + 쿠팡 상품문의 (최근 7일).
/// 같은 문의는 답변 상태만 갱신한다.
#[tauri::command]
async fn collect_inquiries(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    struct Target {
        id: i64,
        market: String,
        label: String,
        creds: HashMap<String, String>,
    }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare("SELECT id, market, label, credentials FROM accounts WHERE connected = 1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let creds_json: String = r.get(3)?;
                Ok(Target {
                    id: r.get(0)?,
                    market: r.get(1)?,
                    label: r.get(2)?,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    let mut results: Vec<serde_json::Value> = Vec::new();
    let mut total_new = 0usize;
    for t in &targets {
        let fetched = match t.market.as_str() {
            "스마트스토어" => markets::naver::fetch_inquiries(&t.creds, 7).await,
            "쿠팡" => markets::coupang::fetch_inquiries(&t.creds, 7).await,
            _ => continue,
        };
        match fetched {
            Ok(list) => {
                let mut added = 0usize;
                let db = lock_db(&state)?;
                for q in &list {
                    if q.inquiry_id.is_empty() {
                        continue;
                    }
                    let n = db
                        .execute(
                            "INSERT INTO inquiries
                                 (account_id, inquiry_id, kind, product_name, title, question,
                                  asked_at, answered, answer, customer)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                             ON CONFLICT(account_id, inquiry_id) DO UPDATE SET
                                 answered = excluded.answered,
                                 answer = CASE WHEN excluded.answer != '' THEN excluded.answer ELSE inquiries.answer END",
                            params![
                                t.id, q.inquiry_id, q.kind, q.product_name, q.title, q.question,
                                q.asked_at, q.answered as i64, q.answer, q.customer
                            ],
                        )
                        .unwrap_or(0);
                    if n == 1 {
                        added += 1;
                    }
                }
                total_new += added;
                results.push(serde_json::json!({
                    "market": t.market, "label": t.label, "fetched": list.len(), "error": null
                }));
            }
            Err(e) => results.push(serde_json::json!({
                "market": t.market, "label": t.label, "fetched": 0, "error": e
            })),
        }
    }
    let unanswered: i64 = {
        let db = lock_db(&state)?;
        db.query_row("SELECT COUNT(*) FROM inquiries WHERE answered = 0", [], |r| r.get(0))
            .unwrap_or(0)
    };
    Ok(serde_json::json!({ "results": results, "total_new": total_new, "unanswered": unanswered }))
}

#[derive(Serialize)]
struct InquiryRow {
    id: i64,
    account_id: i64,
    market: String,
    label: String,
    inquiry_id: String,
    kind: String,
    product_name: String,
    title: String,
    question: String,
    asked_at: String,
    answered: bool,
    answer: String,
    customer: String,
}

#[tauri::command]
fn list_inquiries(state: State<AppState>) -> Result<Vec<InquiryRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT q.id, q.account_id, a.market, a.label, q.inquiry_id, q.kind, q.product_name,
                    q.title, q.question, q.asked_at, q.answered, q.answer, q.customer
             FROM inquiries q JOIN accounts a ON a.id = q.account_id
             ORDER BY q.answered ASC, q.asked_at DESC LIMIT 1000",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(InquiryRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                market: r.get(2)?,
                label: r.get(3)?,
                inquiry_id: r.get(4)?,
                kind: r.get(5)?,
                product_name: r.get(6)?,
                title: r.get(7)?,
                question: r.get(8)?,
                asked_at: r.get(9)?,
                answered: r.get::<_, i64>(10)? != 0,
                answer: r.get(11)?,
                customer: r.get(12)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 문의 답변 등록 — 마켓 API 호출 후 로컬 상태 갱신
#[tauri::command]
async fn answer_inquiry(
    state: State<'_, AppState>,
    account_id: i64,
    inquiry_id: String,
    content: String,
) -> Result<String, String> {
    if content.trim().is_empty() {
        return Err("답변 내용을 입력해 주세요".into());
    }
    let (market, creds) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        (market, serde_json::from_str::<HashMap<String, String>>(&creds_json).unwrap_or_default())
    };
    let msg = match market.as_str() {
        "스마트스토어" => markets::naver::answer_inquiry(&creds, &inquiry_id, content.trim()).await?,
        "쿠팡" => markets::coupang::reply_inquiry(&creds, &inquiry_id, content.trim()).await?,
        m => return Err(format!("지원하지 않는 마켓: {}", m)),
    };
    {
        let db = lock_db(&state)?;
        let _ = db.execute(
            "UPDATE inquiries SET answered = 1, answer = ?1 WHERE account_id = ?2 AND inquiry_id = ?3",
            params![content.trim(), account_id, inquiry_id],
        );
    }
    Ok(msg)
}

/// 수집 후 변경점 목록 — 연결된 (원본, 마켓상품 미러) 쌍에서 필드별 차이를 계산.
/// 마켓 API 재호출 없이 로컬 비교라 즉시 반환된다. 값 적용은 apply_collect_diff로.
#[tauri::command]
fn list_collect_diffs(state: State<AppState>) -> Result<Vec<serde_json::Value>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT mp.id, mp.name, a.market, a.label, p.account_id,
                    mp.price, p.price, mp.stock, p.stock, mp.name, p.name,
                    mp.detail_html, p.detail_html, mp.options, p.options,
                    mp.registration, p.registration
             FROM master_uploads u
             JOIN master_products mp ON mp.id = u.master_id
             JOIN accounts a ON a.id = u.account_id
             JOIN products p ON p.account_id = u.account_id AND p.sku = u.market_sku
             WHERE u.uploaded_at != ''",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, String, String, i64, i64, i64, i64, i64, String, String, String, String, String, String, String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?,
                r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?,
                r.get(11)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for (mid, mname, market, label, account_id, m_price, p_price, m_stock, p_stock,
         m_name, p_name, m_detail, p_detail, m_opts, p_opts, m_reg, p_reg) in rows
    {
        let mut push = |field: &str, field_label: &str, local: String, market_v: String| {
            out.push(serde_json::json!({
                "master_id": mid, "master_name": mname, "market": market, "label": label,
                "account_id": account_id, "field": field, "field_label": field_label,
                "local_value": local, "market_value": market_v
            }));
        };
        if m_price != p_price && p_price > 0 {
            push("price", "판매가", m_price.to_string(), p_price.to_string());
        }
        if m_stock != p_stock && p_stock >= 0 {
            push("stock", "재고", m_stock.to_string(), p_stock.to_string());
        }
        if m_name.trim() != p_name.trim() && !p_name.trim().is_empty() {
            push("name", "상품명", m_name.clone(), p_name.clone());
        }
        if m_detail != p_detail && !p_detail.trim().is_empty() {
            push(
                "detail_html", "상세페이지",
                format!("{}자", m_detail.chars().count()),
                format!("{}자", p_detail.chars().count()),
            );
        }
        let option_side = |s: &str| {
            let key = options_market_key(&market);
            parse_options(s)[key].clone()
        };
        let market_options = option_side(&p_opts);
        if option_side(&m_opts) != market_options
            && market_options["groups"].as_array().map_or(false, |groups| !groups.is_empty())
        {
            let count_combos = |value: &serde_json::Value| {
                value["combos"].as_array().map(|a| a.len()).unwrap_or(0)
            };
            push(
                "options", "옵션",
                format!("조합 {}개", count_combos(&option_side(&m_opts))),
                format!("조합 {}개", count_combos(&market_options)),
            );
        }
        // registration 개별 키 비교 — 마켓값이 있고 원본값과 다를 때만
        let m_regv: serde_json::Value = serde_json::from_str(&m_reg).unwrap_or_default();
        let p_regv: serde_json::Value = serde_json::from_str(&p_reg).unwrap_or_default();
        for (key, klabel) in [
            ("delivery_charge", "배송비"),
            ("free_ship_over_amount", "무료배송 기준"),
            ("return_charge", "반품배송비"),
            ("exchange_charge", "교환배송비"),
            ("naver_category_id", "네이버 카테고리"),
            ("coupang_category_code", "쿠팡 카테고리"),
            ("brand", "브랜드"),
            ("manufacturer", "제조사"),
            ("naver_keywords", "검색 태그"),
        ] {
            let pv = p_regv[key].as_str().unwrap_or("").trim().to_string();
            let mv = m_regv[key].as_str().unwrap_or("").trim().to_string();
            if !pv.is_empty() && pv != mv {
                push(&format!("reg:{}", key), klabel, mv, pv);
            }
        }
    }
    Ok(out)
}

/// 변경점 적용 — 선택한 필드만 마켓상품 미러 값을 원본으로 복사.
/// fields: "price"|"stock"|"name"|"detail_html"|"options"|"reg:<키>"
#[tauri::command]
fn apply_collect_diff(
    state: State<AppState>,
    master_id: i64,
    account_id: i64,
    fields: Vec<String>,
) -> Result<String, String> {
    let db = lock_db(&state)?;
    let mut applied = 0usize;
    for f in &fields {
        let n = if let Some(key) = f.strip_prefix("reg:") {
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("잘못된 등록정보 키: {}", key));
            }
            db.execute(
                &format!(
                    "UPDATE master_products SET registration = json_set(registration, '$.{k}',
                         (SELECT json_extract(p.registration, '$.{k}') FROM products p
                          JOIN master_uploads u ON u.master_id = ?1 AND u.account_id = ?2
                          WHERE u.uploaded_at != '' AND p.account_id = u.account_id AND p.sku = u.market_sku))
                     WHERE id = ?1",
                    k = key
                ),
                params![master_id, account_id],
            )
        } else if f == "options" {
            let (current, incoming, market): (String, String, String) = db.query_row(
                "SELECT mp.options, p.options, a.market
                 FROM master_products mp
                 JOIN master_uploads u ON u.master_id = mp.id AND u.account_id = ?2
                 JOIN products p ON p.account_id = u.account_id AND p.sku = u.market_sku
                 JOIN accounts a ON a.id = u.account_id
                 WHERE mp.id = ?1 AND u.uploaded_at != ''",
                params![master_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).map_err(|e| e.to_string())?;
            let opposite_market = if market == "스마트스토어" { "쿠팡" } else { "스마트스토어" };
            let has_opposite_upload: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM master_uploads u JOIN accounts a ON a.id=u.account_id
                               WHERE u.master_id=?1 AND u.uploaded_at != '' AND a.market=?2)",
                params![master_id, opposite_market], |r| r.get(0),
            ).unwrap_or(false);
            let merged = merge_market_options(&current, &incoming, &market, !has_opposite_upload);
            db.execute("UPDATE master_products SET options = ?1 WHERE id = ?2", params![merged, master_id])
        } else {
            let col = match f.as_str() {
                "price" => "price", "stock" => "stock", "name" => "name",
                "detail_html" => "detail_html",
                other => return Err(format!("지원하지 않는 필드: {}", other)),
            };
            db.execute(
                &format!(
                    "UPDATE master_products SET {c} =
                         (SELECT p.{c} FROM products p
                          JOIN master_uploads u ON u.master_id = ?1 AND u.account_id = ?2
                          WHERE u.uploaded_at != '' AND p.account_id = u.account_id AND p.sku = u.market_sku)
                     WHERE id = ?1", c = col
                ),
                params![master_id, account_id],
            )
        };
        applied += n.map_err(|e| e.to_string())?;
        let _ = applied; // 행 수는 항상 1 — 필드 수로 보고
    }
    let registration_raw: String = db.query_row(
        "SELECT registration FROM master_products WHERE id = ?1",
        params![master_id], |r| r.get(0),
    ).map_err(|e| e.to_string())?;
    let mut registration = parse_registration(&registration_raw);
    fill_linked_categories(&db, &mut registration);
    db.execute(
        "UPDATE master_products SET registration = ?1 WHERE id = ?2",
        params![registration.to_string(), master_id],
    ).map_err(|e| e.to_string())?;

    Ok(format!("{}개 항목을 원본에 적용했습니다", fields.len()))
}

/// 수집분 초기화 — 마켓에서 가져온 상품(마켓상품 미러 + 수집으로 생성된 원본)을 전부 삭제.
/// 직접 생성한 원본(source_market 없음)은 남긴다. 재수집하면 새 수집 로직으로 다시 채워진다.
#[tauri::command]
fn reset_collected_products(state: State<AppState>) -> Result<String, String> {
    let db = lock_db(&state)?;
    let masters = db
        .execute(
            "DELETE FROM master_products WHERE source_market != '' AND source_market IS NOT NULL",
            [],
        )
        .map_err(|e| e.to_string())?;
    let uploads = db
        .execute(
            "DELETE FROM master_uploads WHERE master_id NOT IN (SELECT id FROM master_products)",
            [],
        )
        .unwrap_or(0);
    let products = db.execute("DELETE FROM products", []).map_err(|e| e.to_string())?;
    Ok(format!(
        "수집분 초기화 — 마켓상품 {}건 · 수집 원본 {}건 · 연결 이력 {}건 삭제",
        products, masters, uploads
    ))
}

/* ───────────────────────── 마켓 공지사항 수집 ───────────────────────── */

/// 마켓 공지사항 — 공개 API만 사용 (로그인·계정 불필요).
/// 쿠팡: 개발자센터(Zendesk) 공지 JSON API. 네이버: 커머스API 공식 GitHub 공지 카테고리.
#[tauri::command]
async fn fetch_market_notices() -> Result<Vec<serde_json::Value>, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .user_agent("marketai-app")
        .build()
        .map_err(|e| e.to_string())?;
    let mut out: Vec<serde_json::Value> = Vec::new();

    // 쿠팡 — Zendesk Help Center 공개 API (Notices 섹션)
    let coupang_url = "https://developers.coupangcorp.com/api/v2/help_center/ko/sections/360004133493/articles.json?per_page=30&sort_by=created_at&sort_order=desc";
    match client.get(coupang_url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                for a in body["articles"].as_array().unwrap_or(&Vec::new()) {
                    out.push(serde_json::json!({
                        "market": "쿠팡",
                        "title": a["title"].as_str().unwrap_or(""),
                        "url": a["html_url"].as_str().unwrap_or(""),
                        "date": a["created_at"].as_str().unwrap_or("").chars().take(10).collect::<String>(),
                    }));
                }
            }
        }
        Ok(resp) => out.push(serde_json::json!({
            "market": "쿠팡", "title": format!("공지 조회 실패 ({})", resp.status()),
            "url": "", "date": "", "error": true
        })),
        Err(e) => out.push(serde_json::json!({
            "market": "쿠팡", "title": format!("공지 조회 실패: {}", e), "url": "", "date": "", "error": true
        })),
    }

    // 네이버 — 커머스API 공식 기술지원 GitHub의 '공지사항' 카테고리 (오름차순이라 마지막 2페이지에서 수집)
    let gh_base = "https://api.github.com/repos/commerce-api-naver/commerce-api/discussions?per_page=100";
    let mut naver_notices: Vec<serde_json::Value> = Vec::new();
    let first = client
        .get(format!("{}&page=1", gh_base))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await;
    if let Ok(resp) = first {
        // Link 헤더에서 마지막 페이지 번호 추출
        let last_page: u32 = resp
            .headers()
            .get("link")
            .and_then(|v| v.to_str().ok())
            .and_then(|l| {
                l.split(',').find(|s| s.contains("rel=\"last\"")).and_then(|s| {
                    s.split("page=").last()?.split('>').next()?.parse().ok()
                })
            })
            .unwrap_or(1);
        for page in [last_page, last_page.saturating_sub(1).max(1)] {
            if let Ok(resp) = client
                .get(format!("{}&page={}", gh_base, page))
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
            {
                if let Ok(body) = resp.json::<serde_json::Value>().await {
                    for d in body.as_array().unwrap_or(&Vec::new()) {
                        if d["category"]["name"].as_str() == Some("공지사항") {
                            naver_notices.push(serde_json::json!({
                                "market": "스마트스토어",
                                "title": d["title"].as_str().unwrap_or(""),
                                "url": d["html_url"].as_str().unwrap_or(""),
                                "date": d["created_at"].as_str().unwrap_or("").chars().take(10).collect::<String>(),
                            }));
                        }
                    }
                }
            }
            if page == 1 {
                break;
            }
        }
    }
    if naver_notices.is_empty() {
        naver_notices.push(serde_json::json!({
            "market": "스마트스토어", "title": "공지 조회 실패 (GitHub API)", "url": "", "date": "", "error": true
        }));
    }
    out.extend(naver_notices);

    // 최신순 정렬 (에러 라인은 맨 뒤)
    out.sort_by(|a, b| {
        let (ea, eb) = (a["error"].as_bool().unwrap_or(false), b["error"].as_bool().unwrap_or(false));
        eb.cmp(&ea).reverse().then(
            b["date"].as_str().unwrap_or("").cmp(a["date"].as_str().unwrap_or("")),
        )
    });
    Ok(out)
}

/* ───────────────────────── 연동: 마켓 상품등록 ───────────────────────── */

/// 로컬 상품을 대상 계정의 마켓에 실제 등록(상품등록 API 호출).
/// 성공 시 로컬에도 대상 계정으로 복사하고, 마켓이 상품번호를 주면 SKU로 저장(11번가 등 이후 동기화용).
#[tauri::command]
async fn register_product_to_market(
    state: State<'_, AppState>,
    product_id: i64,
    target_account_id: i64,
) -> Result<String, String> {
    // 1) 스냅샷
    let (mut listing, market, mut creds, registration) = {
        let db = lock_db(&state)?;
        let (listing0, registration, options_raw) = db
            .query_row(
                "SELECT name, sku, price, stock, image_url, detail_html, options, registration
                 FROM products WHERE id = ?1",
                params![product_id],
                |r| {
                    let options_raw: String = r.get(6)?;
                    let registration_raw: String = r.get(7)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        options_raw,
                        registration_raw,
                    ))
                },
            )
            .map(|(name, sku, price, stock, image_url, detail_html, options_raw, registration_raw)| {
                let registration = parse_registration(&registration_raw);
                let listing = markets::NewListing {
                    name, sku, price, stock, image_url, detail_html,
                    brand: registration_string(&registration, "brand"),
                    manufacturer: registration_string(&registration, "manufacturer"),
                    keywords: registration_list(&registration, "keywords", 20),
                    additional_images: registration_list(&registration, "additional_images", 9),
                    option_groups: vec![],
                    option_combos: vec![],
                    sale_price: 0,
                };
                (listing, registration, options_raw)
            })
            .map_err(|_| "상품을 찾을 수 없습니다".to_string())?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![target_account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "대상 계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        let mut listing = listing0;
        let options_v = parse_options(&options_raw);
        listing.option_groups = options_to_listing(&options_v, &market);
        listing.option_combos = options_to_combos(&options_v, &market);
        (listing, market, creds, registration)
    };

    apply_registration_profile(&mut listing, &market, &mut creds, &registration);

    // 2) 마켓 상품등록 API 호출 (락 없이)
    let registered = markets::register_product(&market, &creds, &listing).await?;

    // 3) 로컬 반영: 대상 계정으로 복사 (마켓 상품번호가 있으면 SKU로 사용)
    let local_sku = registered
        .market_product_no
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| listing.sku.clone());
    {
        let opts_json = listing_options_json(&listing)?;
        let db = lock_db(&state)?;
        db.execute(
            "INSERT INTO products
                 (account_id, name, sku, price, stock, status, image_url, detail_html, options, registration)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(account_id, sku) DO UPDATE SET
                 name = excluded.name,
                 price = excluded.price,
                 stock = excluded.stock,
                 status = excluded.status,
                 image_url = excluded.image_url,
                 detail_html = excluded.detail_html,
                 options = excluded.options,
                 registration = excluded.registration",
            params![
                target_account_id,
                listing.name,
                local_sku,
                listing.price,
                listing.stock,
                stock_status(listing.stock),
                listing.image_url,
                listing.detail_html,
                opts_json,
                serde_json::to_string(&registration).map_err(|e| e.to_string())?
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(registered.message)
}

/* ───────────────────────── 원본 상품 (마스터) ───────────────────────── */

#[derive(Serialize)]
struct MasterProductRow {
    id: i64,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    image_url: String,
    detail_html: String,
    options: serde_json::Value,
    registration: serde_json::Value,
    source_market: String,
    source_sku: String,
    source_type: String,
    source_channel: String,
    source_url: String,
    source_account_id: i64,
    source_collected_at: String,
    /// 로컬 이미지 파일명 목록 (최대 10장, 첫 장=대표)
    local_images: Vec<String>,
    /// 파일명 → 발급된 공개 URL 캐시
    published_urls: serde_json::Value,
    /// 상세페이지용 이미지 파일명 목록 (순서대로 <img>로 조립됨)
    detail_images: Vec<String>,
    /// 수집 원본(마켓 복사본)의 현재 상품명 — 수집처와 연결이 살아 있을 때만 채워진다
    source_name: String,
    /// 상품 정리용 메타 — 메모·작업 단계·즐겨찾기·사용자 정의 라벨
    memo: String,
    stage: String,
    favorite: i64,
    labels: Vec<String>,
    uploads: Vec<MasterUploadRow>,
    failed_uploads: Vec<MasterUploadRow>,
}

#[derive(Serialize)]
struct MasterUploadRow {
    account_id: i64,
    market: String,
    label: String,
    business_name: String,
    market_sku: String,
    uploaded_at: String,
    message: String,
    /// 배포된 계정에서 이 상품으로 판매된 수량 (취소 제외)
    sold: i64,
    /// 마지막으로 확인/조작한 판매상태 + 시각 (상태확인·판매중지/재개 시 갱신)
    last_status: String,
    last_status_at: String,
    /// 쿠팡 노출상품ID (productId) — 상태확인 시 저장. 실제 상품 페이지 링크에 사용.
    display_product_id: String,
}

/// DB 자가 복구 — 유효하지 않은 UTF-8/JSON을 가진 컬럼을 유효한 기본값으로 되돌린다.
/// 부팅 시 자동 실행 + 원격/수동 트리거. 상품조회가 "절대 안 깨지도록" 데이터 자체를 정상화한다.
/// 반환: 정리한 셀 개수 요약.
fn repair_db_conn(conn: &rusqlite::Connection) -> Result<serde_json::Value, String> {
    // (테이블, [(JSON 컬럼, 기본값)]) — 손상 시 되돌릴 안전한 기본값
    let targets: &[(&str, &[(&str, &str)])] = &[
        ("master_products", &[
            ("options", "[]"), ("registration", "{}"), ("local_images", "[]"),
            ("published_urls", "[]"), ("detail_images", "[]"), ("labels", "[]"),
        ]),
        ("products", &[("options", "[]"), ("registration", "{}")]),
    ];
    let mut fixed = serde_json::Map::new();
    let mut skipped = serde_json::Map::new();
    let mut total = 0i64;
    for (table, cols) in targets {
        let row_count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap_or(0);
        for (col, default) in *cols {
            let sql = format!("SELECT id, {col} FROM {table} WHERE {col} IS NOT NULL AND {col} != ''");
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            // 저장된 실제 바이트(Text/Blob)를 그대로 읽어 UTF-8·JSON 유효성을 판별한다.
            let bad: Vec<i64> = stmt
                .query_map([], |r| {
                    let id: i64 = r.get(0)?;
                    let raw: Vec<u8> = match r.get_ref(1)? {
                        rusqlite::types::ValueRef::Text(b) => b.to_vec(),
                        rusqlite::types::ValueRef::Blob(b) => b.to_vec(),
                        _ => return Ok((id, true)),
                    };
                    let ok = std::str::from_utf8(&raw)
                        .ok()
                        .map(|s| serde_json::from_str::<serde_json::Value>(s).is_ok())
                        .unwrap_or(false);
                    Ok((id, ok))
                })
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .filter(|(_, ok)| !ok)
                .map(|(id, _)| id)
                .collect();
            // 안전 상한: 손상 판정이 비정상적으로 많으면(탐지 오류 가능) 복구하지 않고 건너뛴다.
            // 실제 데이터 손상은 극소수 행에서만 발생한다 — 대량 판정은 탐지 로직 오류로 간주.
            let cap = std::cmp::max(20, (row_count as f64 * 0.05) as i64);
            if (bad.len() as i64) > cap {
                skipped.insert(format!("{table}.{col}"), serde_json::json!(bad.len()));
                continue;
            }
            for id in &bad {
                let _ = conn.execute(
                    &format!("UPDATE {table} SET {col}=?1 WHERE id=?2"),
                    rusqlite::params![default, id],
                );
            }
            if !bad.is_empty() {
                total += bad.len() as i64;
                fixed.insert(format!("{table}.{col}"), serde_json::json!(bad.len()));
            }
        }
    }
    Ok(serde_json::json!({ "repaired_cells": total, "detail": fixed, "skipped_suspicious": skipped }))
}

/// 동시 편집 잠금 상태 — 프론트가 조회 전용 배너를 표시할 때 쓴다.
#[tauri::command]
fn sync_lock_status(sync: State<RemoteSync>) -> serde_json::Value {
    let editor = sync.editor.load(std::sync::atomic::Ordering::Relaxed);
    let holder = sync.holder.lock().map(|h| h.clone()).unwrap_or_default();
    serde_json::json!({ "editor": editor, "holder": holder })
}

/// 수동/원격 복구 트리거 — 설정 화면 버튼 또는 원격 지원 세션에서 호출한다.
#[tauri::command]
fn repair_database(state: State<AppState>) -> Result<serde_json::Value, String> {
    let db = lock_db(&state)?;
    let result = repair_db_conn(&db)?;
    eprintln!("[repair] 수동 복구 실행: {}", result);
    Ok(result)
}

#[tauri::command]
fn list_master_products(state: State<AppState>) -> Result<Vec<MasterProductRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT id, name, sku, price, stock, image_url, detail_html, options, registration, source_market, source_sku,
                    local_images, published_urls, detail_images,
                    source_type, source_channel, source_url, source_account_id, source_collected_at,
                    memo, stage, favorite, labels,
                    COALESCE(NULLIF((SELECT p.name FROM products p
                                     WHERE p.account_id = master_products.source_account_id
                                       AND p.sku = master_products.source_sku LIMIT 1), ''),
                             json_extract(registration, '$.source_title'), '') AS source_name
             FROM master_products ORDER BY id DESC LIMIT 5000",
        )
        .map_err(|e| e.to_string())?;
    // 손상 내성: 어떤 컬럼이 유효하지 않은 UTF-8/JSON이어도 한 행이 전체 목록을 죽이지 않도록,
    // 모든 텍스트 컬럼을 바이트로 읽어 손실 없이 문자열로 바꾸고 JSON은 실패 시 기본값으로 폴백한다.
    // (원격 스냅샷·비정상 종료 등으로 특정 행이 깨져도 상품조회는 항상 동작해야 한다.)
    let lossy = |r: &rusqlite::Row, i: usize| -> String {
        match r.get::<_, Vec<u8>>(i) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => r.get::<_, String>(i).unwrap_or_default(),
        }
    };
    let mut rows = stmt
        .query_map([], |r| {
            Ok(MasterProductRow {
                id: r.get(0).unwrap_or_default(),
                name: lossy(r, 1),
                sku: lossy(r, 2),
                price: r.get(3).unwrap_or_default(),
                stock: r.get(4).unwrap_or_default(),
                image_url: lossy(r, 5),
                detail_html: lossy(r, 6),
                options: serde_json::from_str(&lossy(r, 7)).unwrap_or_default(),
                registration: serde_json::from_str(&lossy(r, 8)).unwrap_or_default(),
                source_market: lossy(r, 9),
                source_sku: lossy(r, 10),
                local_images: serde_json::from_str(&lossy(r, 11)).unwrap_or_default(),
                published_urls: serde_json::from_str(&lossy(r, 12)).unwrap_or_default(),
                detail_images: serde_json::from_str(&lossy(r, 13)).unwrap_or_default(),
                source_type: lossy(r, 14),
                source_channel: lossy(r, 15),
                source_url: lossy(r, 16),
                source_account_id: r.get(17).unwrap_or_default(),
                source_collected_at: lossy(r, 18),
                memo: lossy(r, 19),
                stage: lossy(r, 20),
                favorite: r.get(21).unwrap_or_default(),
                labels: serde_json::from_str(&lossy(r, 22)).unwrap_or_default(),
                source_name: lossy(r, 23),
                uploads: vec![],
                failed_uploads: vec![],
            })
        })
        .map_err(|e| e.to_string())?
        // 예상 못 한 행 오류가 나도 그 행만 건너뛰고 나머지는 모두 반환한다.
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    // 업로드 이력 붙이기
    let mut up_stmt = db
        .prepare(
            "SELECT u.master_id, u.account_id, a.market, a.label, b.name, u.market_sku, u.uploaded_at, u.message,
                    COALESCE((SELECT SUM(o.qty) FROM orders o
                              JOIN master_products mp ON mp.id = u.master_id
                              WHERE o.account_id = u.account_id AND o.product = mp.name
                                AND o.status NOT IN ('취소요청','취소완료')), 0),
                    u.last_status, u.last_status_at, u.display_product_id
             FROM master_uploads u
             JOIN accounts a ON a.id = u.account_id
             JOIN businesses b ON b.id = a.business_id",
        )
        .map_err(|e| e.to_string())?;
    let ups: Vec<(i64, MasterUploadRow)> = up_stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                MasterUploadRow {
                    account_id: r.get(1)?,
                    market: r.get(2)?,
                    label: r.get(3)?,
                    business_name: r.get(4)?,
                    market_sku: r.get(5)?,
                    uploaded_at: r.get(6)?,
                    message: r.get(7)?,
                    sold: r.get(8)?,
                    last_status: r.get(9)?,
                    last_status_at: r.get(10)?,
                    display_product_id: r.get(11)?,
                },
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    for (mid, up) in ups {
        if let Some(row) = rows.iter_mut().find(|r| r.id == mid) {
            if up.uploaded_at.trim().is_empty() {
                row.failed_uploads.push(up);
            } else {
                row.uploads.push(up);
            }
        }
    }
    Ok(rows)
}

/// 마켓 상품(products 행)을 원본 상품으로 가져오기 — SKU 중복 시 갱신
/// 상품 정리용 메타(메모·단계·즐겨찾기·라벨) 저장 — 상품 데이터와 분리된 가벼운 갱신.
/// 라벨은 사용자가 자유롭게 정하는 문자열 목록이며 공백 항목은 걸러 저장한다.
#[tauri::command]
fn set_master_organize(
    state: State<AppState>,
    id: i64,
    memo: String,
    stage: String,
    favorite: bool,
    labels: Vec<String>,
) -> Result<(), String> {
    let cleaned: Vec<String> = labels
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let labels_json = serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".into());
    let db = lock_db(&state)?;
    let n = db
        .execute(
            "UPDATE master_products SET memo = ?1, stage = ?2, favorite = ?3, labels = ?4 WHERE id = ?5",
            params![memo.trim(), stage.trim(), favorite as i64, labels_json, id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("상품을 찾을 수 없습니다".into());
    }
    Ok(())
}

/// 도매매 상품 검색 — 위탁 소싱용 (설정의 OpenAPI 키 사용).
/// kind: kw(키워드, 기본) | id(판매자 아이디) | itemNo(상품번호), 가격 필터는 서버(mnp/mxp) 적용.
#[tauri::command]
async fn domeme_search(
    app: tauri::AppHandle,
    keyword: String,
    page: Option<i64>,
    kind: Option<String>,
    min_price: Option<i64>,
    max_price: Option<i64>,
) -> Result<serde_json::Value, String> {
    let key = load_settings(&app).domeme_api_key;
    markets::domeme::search_items(
        &key,
        kind.as_deref().unwrap_or("kw"),
        &keyword,
        page.unwrap_or(1),
        min_price.unwrap_or(0),
        max_price.unwrap_or(0),
    )
    .await
}

/// 도매매 상품 가져오기 — 상세를 조회해 위탁 원본상품으로 저장.
/// 신규 SKU(DM-{상품번호})만 생성하고 기존은 건너뛴다(수집 자동 가져오기 정책과 동일).
/// 판매가 = 도매가 × (1 + 위탁 기본 마진%) 100원 단위 올림.
#[tauri::command]
async fn domeme_import(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    item_nos: Vec<String>,
) -> Result<serde_json::Value, String> {
    if item_nos.is_empty() {
        return Err("가져올 상품을 선택하세요".into());
    }
    // 대량 수집 방지 — API 쿼터 보호 + 검토 없는 무더기 등록을 막는다
    if item_nos.len() > 20 {
        return Err(format!(
            "대량 수집 방지 — 한 번에 최대 20개까지 가져올 수 있습니다 (선택 {}개)",
            item_nos.len()
        ));
    }
    let settings = load_settings(&app);
    let key = settings.domeme_api_key.clone();
    let margin_pct = settings
        .fee_presets
        .get("margin_위탁")
        .and_then(|v| v.first().copied())
        .unwrap_or(15)
        .clamp(0, 500);
    // 기본 사업자 — 위탁 수집은 기본 사업자 소속으로 배정
    let default_biz: i64 = {
        let db = lock_db(&state)?;
        db.query_row("SELECT MIN(id) FROM businesses", [], |r| r.get::<_, Option<i64>>(0))
            .ok()
            .flatten()
            .unwrap_or(0)
    };
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut imported_ids: Vec<i64> = Vec::new();
    let mut imported_titles: Vec<(i64, String)> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for no in item_nos.iter().take(50) {
        let view = match markets::domeme::item_view(&key, no).await {
            Ok(v) => v,
            Err(e) => {
                failed.push(format!("{}: {}", no, e));
                continue;
            }
        };
        let title = view["basis"]["title"].as_str().unwrap_or("").trim().to_string();
        if title.is_empty() {
            failed.push(format!("{}: 상품명 없음", no));
            continue;
        }
        let cost = markets::domeme::parse_supply_price(&view["price"]["supply"])
            .max(markets::domeme::parse_supply_price(&view["price"]["dome"]));
        let sale_price = if cost > 0 {
            let raw = (cost as f64) * (1.0 + (margin_pct as f64) / 100.0);
            (((raw / 100.0).ceil()) as i64) * 100
        } else {
            0
        };
        let stock = view["qty"]["inventory"].as_i64().unwrap_or(-1);
        let detail_html = markets::domeme::fetch_detail_html(&view).await;
        // 썸네일 폴백: 마켓 썸네일 → 상세페이지 첫 이미지 (없으면 빈 값 — AI 상품화가 생성)
        let mut thumb = view["thumb"]["large"]
            .as_str()
            .or_else(|| view["thumb"]["small"].as_str())
            .unwrap_or("")
            .to_string();
        if thumb.trim().is_empty() {
            if let Some(cap) = regex::Regex::new(r#"<img[^>]+src=["']?(https?://[^"'\s>]+)"#)
                .ok()
                .and_then(|re| re.captures(&detail_html))
            {
                thumb = cap[1].to_string();
            }
        }
        // 상세페이지 이미지 수집 — 추가 썸네일(대표 외 9장)과 상세 이미지 소스(최대 20장)로 활용
        let mut detail_urls: Vec<String> = Vec::new();
        if let Ok(re) = regex::Regex::new(r#"<img[^>]+src=["']?(https?://[^"'\s>]+)"#) {
            for cap in re.captures_iter(&detail_html) {
                let u = cap[1].to_string();
                if !detail_urls.contains(&u) {
                    detail_urls.push(u);
                }
                if detail_urls.len() >= 20 {
                    break;
                }
            }
        }
        let additional_images: Vec<String> = detail_urls
            .iter()
            .filter(|u| **u != thumb)
            .take(9)
            .cloned()
            .collect();
        let delivery_fee = view["deli"]["supply"]["fee"]
            .as_i64()
            .or_else(|| view["deli"]["dome"]["fee"].as_i64())
            .unwrap_or(0);
        let sku = format!("DM-{}", no.trim());
        let registration = serde_json::json!({
            "product_type": "위탁",
            "source_site": "도매매",
            "source_url": format!("https://domeggook.com/{}", no.trim()),
            "source_title": title,
            "cost_price": cost,
            "cost_currency": "KRW",
            "agent_margin_pct": margin_pct,
            "delivery_fee": delivery_fee.max(0),
            "naver_name": title,
            "coupang_name": title,
            "additional_images": additional_images,
            "source_detail_images": detail_urls,
            "supplier": view["seller"]["nick"].as_str().or(view["seller"]["id"].as_str()).unwrap_or(""),
            "target_business_id": if default_biz > 0 { serde_json::json!(default_biz) } else { serde_json::Value::Null },
        })
        .to_string();
        {
            let db = lock_db(&state)?;
            let inserted = db
                .execute(
                    "INSERT INTO master_products
                         (name, sku, price, stock, image_url, detail_html, options, registration,
                          source_market, source_sku, source_type, source_channel, source_collected_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, '{}', ?7, '도매매', ?8, 'market_api', '도매매', datetime('now','localtime'))
                     ON CONFLICT(sku) DO NOTHING",
                    params![title, sku, sale_price, stock, thumb, detail_html, registration, no.trim()],
                )
                .map_err(|e| e.to_string())?;
            if inserted > 0 {
                imported += 1;
                let new_id = db.last_insert_rowid();
                imported_ids.push(new_id);
                imported_titles.push((new_id, title.clone()));
            } else {
                skipped += 1;
            }
        }
        // 연속 호출 완화 — 도매꾹 API 예의상 간격
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    // ── 제목 재작성 + 카테고리 자동 지정 — 도매식 키워드 나열 제목을 판매용으로.
    //    codex 1회 호출(최대 20개), 실패해도 가져오기 자체는 유지된다.
    let mut renamed = 0usize;
    let mut categorized = 0usize;
    if !imported_titles.is_empty() {
        let items_json = serde_json::to_string(
            &imported_titles
                .iter()
                .map(|(id, t)| serde_json::json!({ "id": id, "title": t }))
                .collect::<Vec<_>>(),
        )
        .unwrap_or_default();
        let (m2, e2) = (settings.ai_model.clone(), settings.ai_effort.clone());
        let refined = tauri::async_runtime::spawn_blocking(move || {
            ai::ensure_installed()?;
            ai::refine_import_titles(&items_json, &m2, &e2)
        })
        .await
        .map_err(|e| e.to_string())?;
        // 쿠팡 자동추천용 자격증명 — 연동된 쿠팡 계정이 있으면 추천 API가 링크 테이블보다 정확하다
        let coupang_creds: Option<HashMap<String, String>> = {
            let db = lock_db(&state)?;
            db.query_row(
                "SELECT credentials FROM accounts WHERE market='쿠팡' AND connected=1 LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|j| serde_json::from_str(&j).ok())
        };
        if let Ok(list) = refined {
            for it in list.as_array().cloned().unwrap_or_default() {
                let Some(mid) = it["id"].as_i64() else { continue };
                if !imported_ids.contains(&mid) {
                    continue; // codex가 지어낸 id 방어
                }
                let new_name = it["name"].as_str().unwrap_or("").trim().to_string();
                let cat_hint = it["cat"].as_str().unwrap_or("").trim().to_string();
                if !new_name.is_empty() {
                    let nm: String = new_name.chars().take(100).collect();
                    let db = lock_db(&state)?;
                    let _ = db.execute(
                        "UPDATE master_products
                         SET name = ?1,
                             registration = json_set(registration, '$.naver_name', ?1, '$.coupang_name', ?1)
                         WHERE id = ?2",
                        params![nm, mid],
                    );
                    renamed += 1;
                }
                if cat_hint.is_empty() {
                    continue;
                }
                // 네이버: 힌트로 리프 카테고리 검색 — 전체 힌트 → 어절 조합(%a%b%) → 긴 어절 순 폴백
                let ncode: Option<String> = {
                    let db = lock_db(&state)?;
                    let find = |pat: &str| -> Option<String> {
                        db.query_row(
                            "SELECT code FROM market_categories
                             WHERE market='스마트스토어' AND leaf=1 AND full_name LIKE ?1
                             ORDER BY LENGTH(full_name) LIMIT 1",
                            params![pat],
                            |r| r.get(0),
                        )
                        .ok()
                    };
                    let mut found = find(&format!("%{}%", cat_hint));
                    let tokens: Vec<&str> = cat_hint.split_whitespace().collect();
                    if found.is_none() && tokens.len() > 1 {
                        found = find(&format!("%{}%", tokens.join("%")));
                    }
                    if found.is_none() {
                        let mut toks = tokens.clone();
                        toks.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
                        for t in toks {
                            if t.chars().count() < 2 {
                                continue;
                            }
                            found = find(&format!("%{}%", t));
                            if found.is_some() {
                                break;
                            }
                        }
                    }
                    found
                };
                // 쿠팡: 자동추천 API 우선(정확) — 실패·미연동이면 링크 테이블 폴백
                let mut ccode = String::new();
                if let Some(creds) = coupang_creds.as_ref() {
                    let predict_name = if new_name.is_empty() { cat_hint.clone() } else { new_name.clone() };
                    if let Ok(code) = markets::coupang::predict_category(creds, &predict_name, "", "").await {
                        if code > 0 {
                            ccode = code.to_string();
                        }
                    }
                }
                if ccode.is_empty() {
                    if let Some(nc) = ncode.as_ref() {
                        let db = lock_db(&state)?;
                        ccode = db
                            .query_row(
                                "SELECT coupang_code FROM category_links WHERE naver_code = ?1 LIMIT 1",
                                params![nc],
                                |r| r.get(0),
                            )
                            .unwrap_or_default();
                    }
                }
                if ncode.is_some() || !ccode.is_empty() {
                    let db = lock_db(&state)?;
                    let _ = db.execute(
                        "UPDATE master_products
                         SET registration = json_set(registration, '$.naver_category_id', ?1, '$.coupang_category_code', ?2)
                         WHERE id = ?3",
                        params![ncode.unwrap_or_default(), ccode, mid],
                    );
                    categorized += 1;
                }
            }
        }
    }
    Ok(serde_json::json!({
        "imported": imported, "skipped": skipped, "failed": failed, "ids": imported_ids,
        "renamed": renamed, "categorized": categorized
    }))
}

/// 도매매 위탁 상품 재고 동기화 — 도매매에서 가져온 원본들을 API로 재조회해
/// 재고·품절을 원본에 반영한다. 마켓 반영(품절 push)은 프런트가 이어서 수행한다.
#[tauri::command]
async fn domeme_sync_stock(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    let key = load_settings(&app).domeme_api_key;
    if key.trim().is_empty() {
        return Err("도매매 API 키가 없습니다 — 설정에서 저장하세요".into());
    }
    let rows: Vec<(i64, String, i64, String)> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT id, source_sku, stock, registration FROM master_products
                 WHERE source_channel = '도매매' AND source_sku != '' LIMIT 500",
            )
            .map_err(|e| e.to_string())?;
        let out = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        out
    };
    if rows.is_empty() {
        return Ok(serde_json::json!({
            "checked": 0, "changed": 0, "soldout": [], "price_changed": [], "errors": []
        }));
    }
    let mut checked = 0usize;
    let mut changed = 0usize;
    let mut soldout: Vec<i64> = Vec::new();
    let mut price_changed: Vec<i64> = Vec::new();
    let mut option_changed: Vec<i64> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for (id, no, old_stock, registration_raw) in rows {
        match markets::domeme::item_view(&key, &no).await {
            Ok(view) => {
                checked += 1;
                let status = view["basis"]["status"].as_str().unwrap_or("");
                let mut stock = view["qty"]["inventory"].as_i64().unwrap_or(-1);
                // 판매중지·종료·품절·단종 상태면 재고와 무관하게 품절 취급
                if ["중지", "종료", "품절", "단종"].iter().any(|k| status.contains(k)) {
                    stock = 0;
                }
                if stock >= 0 && stock != old_stock {
                    let db = lock_db(&state)?;
                    let _ = db.execute(
                        "UPDATE master_products SET stock = ?1 WHERE id = ?2",
                        params![stock, id],
                    );
                    changed += 1;
                    if stock == 0 && old_stock != 0 {
                        soldout.push(id);
                    }
                }
                // 도매가 변동 → 원가 갱신 + 저장된 마진율로 판매가 재계산 (100원 단위 올림)
                let new_cost = markets::domeme::parse_supply_price(&view["price"]["supply"])
                    .max(markets::domeme::parse_supply_price(&view["price"]["dome"]));
                if new_cost > 0 {
                    let reg = parse_registration(&registration_raw);
                    let old_cost = reg["cost_price"].as_i64().unwrap_or(0);
                    if old_cost != new_cost {
                        let margin = reg["agent_margin_pct"].as_i64().unwrap_or(15).clamp(0, 500);
                        let raw = (new_cost as f64) * (1.0 + (margin as f64) / 100.0);
                        let new_price = (((raw / 100.0).ceil()) as i64) * 100;
                        let db = lock_db(&state)?;
                        let _ = db.execute(
                            "UPDATE master_products SET price = ?1,
                                 registration = json_set(registration, '$.cost_price', ?2)
                             WHERE id = ?3",
                            params![new_price, new_cost, id],
                        );
                        changed += 1;
                        price_changed.push(id);
                    }
                }
                // 옵션 재고·추가금 동기화 — selectOpt 값이름을 원본 옵션 값과 매칭해 갱신
                let opt_updates = markets::domeme::extract_option_updates(&view);
                if !opt_updates.is_empty() {
                    let db = lock_db(&state)?;
                    let options_raw: String = db
                        .query_row(
                            "SELECT options FROM master_products WHERE id = ?1",
                            params![id],
                            |r| r.get(0),
                        )
                        .unwrap_or_default();
                    let mut opts_v = parse_options(&options_raw);
                    let mut touched = false;
                    for mk in ["naver", "coupang"] {
                        if let Some(gs) = opts_v[mk]["groups"].as_array_mut() {
                            for g in gs {
                                if let Some(items) = g["items"].as_array_mut() {
                                    for it in items {
                                        // 원본 옵션명(source_value) 우선 매칭 — 이름을 바꿔도 수집처와 연결 유지
                                        let src = it["source_value"].as_str().unwrap_or("").to_string();
                                        let val = it["value"].as_str().unwrap_or("").to_string();
                                        if let Some((_, st, pr)) = opt_updates
                                            .iter()
                                            .find(|(n, _, _)| (!src.is_empty() && *n == src) || *n == val)
                                        {
                                            if let Some(s) = st {
                                                if it["stock"].as_i64() != Some(*s) {
                                                    it["stock"] = serde_json::json!(s);
                                                    touched = true;
                                                }
                                            }
                                            if let Some(p) = pr {
                                                if it["price"].as_i64() != Some(*p) {
                                                    it["price"] = serde_json::json!(p);
                                                    touched = true;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(cs) = opts_v[mk]["combos"].as_array_mut() {
                            for c in cs {
                                let join = |v: &serde_json::Value| {
                                    v.as_array()
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(|x| x.as_str())
                                                .collect::<Vec<_>>()
                                                .join("/")
                                        })
                                        .unwrap_or_default()
                                };
                                // 원본 조합(source_values) 우선 매칭 — 번역·개명 후에도 연결 유지
                                let src_joined = join(&c["source_values"]);
                                let joined = join(&c["values"]);
                                if let Some((_, st, pr)) = opt_updates.iter().find(|(n, _, _)| {
                                    (!src_joined.is_empty() && *n == src_joined) || *n == joined
                                }) {
                                    if let Some(s) = st {
                                        if c["stock"].as_i64() != Some(*s) {
                                            c["stock"] = serde_json::json!(s);
                                            touched = true;
                                        }
                                    }
                                    if let Some(p) = pr {
                                        if c["price"].as_i64() != Some(*p) {
                                            c["price"] = serde_json::json!(p);
                                            touched = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if touched {
                        let _ = db.execute(
                            "UPDATE master_products SET options = ?1 WHERE id = ?2",
                            params![opts_v.to_string(), id],
                        );
                        changed += 1;
                        if !option_changed.contains(&id) {
                            option_changed.push(id);
                        }
                    }
                }
            }
            Err(e) => errors.push(format!("{}: {}", no, e)),
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    Ok(serde_json::json!({
        "checked": checked, "changed": changed, "soldout": soldout, "price_changed": price_changed,
        "option_changed": option_changed,
        "errors": errors.into_iter().take(5).collect::<Vec<_>>()
    }))
}

#[tauri::command]
fn import_product_to_master(state: State<AppState>, product_id: i64) -> Result<String, String> {
    let db = lock_db(&state)?;
    let n = db
        .execute(
            "INSERT INTO master_products
             (name, sku, price, stock, image_url, detail_html, options, registration, source_market, source_sku,
              source_type, source_channel, source_account_id, source_collected_at)
             SELECT p.name, p.sku, p.price, p.stock, p.image_url, p.detail_html, p.options, p.registration,
                    a.market, p.sku, 'market_api', a.market, a.id, datetime('now', 'localtime')
             FROM products p JOIN accounts a ON a.id = p.account_id WHERE p.id = ?1
             ON CONFLICT(sku) DO UPDATE SET
                 name = excluded.name, price = excluded.price, stock = excluded.stock,
                 image_url = excluded.image_url, detail_html = excluded.detail_html,
                 options = excluded.options, registration = excluded.registration,
                 source_market = excluded.source_market, source_sku = excluded.source_sku,
                 source_type = 'market_api', source_channel = excluded.source_channel,
                 source_account_id = excluded.source_account_id,
                 source_collected_at = excluded.source_collected_at"
            ,
            params![product_id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("상품을 찾을 수 없습니다".into());
    }
    Ok("원본 상품으로 가져왔습니다".into())
}

/// 선택한 마켓상품들을 원본상품으로 일괄 가져오기 + 자동 연결.
/// 수집이 자동으로 원본을 만들지 않으므로(선택 방식), 이 커맨드로 고른 것만 원본화한다.
/// 신규 SKU만 생성(기존 원본은 사용자 편집본이라 덮지 않음), 같은 SKU는 master_uploads로 자동 연결.
#[tauri::command]
fn import_products_to_masters(
    state: State<AppState>,
    product_ids: Vec<i64>,
) -> Result<serde_json::Value, String> {
    if product_ids.is_empty() {
        return Err("선택된 상품이 없습니다".into());
    }
    let db = lock_db(&state)?;
    let placeholders = product_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    // 1) 신규 SKU만 원본 생성 (수집 이미지도 collected_images로 보존)
    let imported = db
        .execute(
            &format!(
                "INSERT INTO master_products
                     (name, sku, price, stock, image_url, detail_html, options, registration, source_market, source_sku,
                      source_type, source_channel, source_account_id, source_collected_at)
                 SELECT p.name, p.sku, p.price, p.stock, p.image_url, p.detail_html, p.options,
                        CASE WHEN p.images != '[]'
                             THEN json_set(p.registration, '$.collected_images', json(p.images))
                             ELSE p.registration END,
                        a.market, p.sku, 'market_api', a.market, a.id, datetime('now', 'localtime')
                 FROM products p JOIN accounts a ON a.id = p.account_id
                 WHERE p.id IN ({}) AND p.sku NOT IN (SELECT sku FROM master_products)",
                placeholders
            ),
            rusqlite::params_from_iter(product_ids.iter()),
        )
        .map_err(|e| e.to_string())?;
    // 2) 같은 SKU 원본에 자동 연결 (상태확인·재고·가격 반영이 바로 동작)
    let linked = db
        .execute(
            &format!(
                "INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at, message, item_code)
                 SELECT mp.id, p.account_id, p.sku, datetime('now', 'localtime'),
                        '상품수집에서 선택 가져오기', CASE WHEN a.market = '스마트스토어' THEN p.origin_no ELSE '' END
                 FROM products p JOIN master_products mp ON mp.sku = p.sku
                 JOIN accounts a ON a.id = p.account_id
                 WHERE p.id IN ({})
                 ON CONFLICT(master_id, account_id) DO UPDATE SET
                     market_sku = excluded.market_sku,
                     uploaded_at = excluded.uploaded_at,
                     message = excluded.message,
                     item_code = CASE WHEN excluded.item_code != '' THEN excluded.item_code ELSE master_uploads.item_code END",
                placeholders
            ),
            rusqlite::params_from_iter(product_ids.iter()),
        )
        .unwrap_or(0);
    Ok(serde_json::json!({ "imported": imported, "linked": linked }))
}

/// 3가격 동기화 — 원본가(old→new) 변경 시, 이전 원본가와 같았거나 비어 있는
/// 쿠팡(coupang_price)/스마트스토어(naver_price) 가격을 새 원본가로 맞춘다.
/// 마켓 가격을 직접 다르게 정한 경우에는 그 값을 유지한다.
fn sync_market_prices_with_master(registration_json: &str, old_price: i64, new_price: i64) -> String {
    if old_price < 0 || old_price == new_price || new_price <= 0 {
        return registration_json.to_string();
    }
    let mut reg: serde_json::Value =
        serde_json::from_str(registration_json).unwrap_or(serde_json::json!({}));
    for key in ["naver_price", "coupang_price"] {
        let follows = reg[key]
            .as_i64()
            .or_else(|| reg[key].as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            .map_or(true, |v| v <= 0 || v == old_price);
        if follows {
            reg[key] = serde_json::json!(new_price.to_string());
        }
    }
    serde_json::to_string(&reg).unwrap_or_else(|_| registration_json.to_string())
}

#[tauri::command]
fn update_master_product(
    state: State<AppState>,
    id: i64,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    image_url: String,
    detail_html: String,
    options_json: String,
    registration_json: String,
) -> Result<(), String> {
    let db = lock_db(&state)?;
    let (old_price, existing_registration): (i64, String) = db
        .query_row(
            "SELECT price, registration FROM master_products WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| e.to_string())?;
    let registration_json = serde_json::to_string(&merge_registration(
        &existing_registration,
        &registration_json,
    ))
    .map_err(|e| e.to_string())?;
    // 3가격 동기화 — 원본가가 바뀌면, 이전 원본가와 같았거나(=따로 지정 안 함)
    // 비어 있는 쿠팡/스마트스토어 가격은 새 원본가를 따라간다.
    // (마켓 가격을 직접 다르게 정한 상품만 그 값을 유지한다)
    let registration_json = sync_market_prices_with_master(&registration_json, old_price, price);
    // 원제목이 바뀌면, 마켓별 상품명이 기존 원제목과 같았던 것(=따로 수정 안 함)만 새 제목으로 따라간다.
    let registration_json = {
        let old_name: String = db
            .query_row("SELECT name FROM master_products WHERE id=?1", params![id], |r| r.get(0))
            .unwrap_or_default();
        let new_name = name.trim();
        if !old_name.trim().is_empty() && old_name.trim() != new_name {
            let mut reg: serde_json::Value =
                serde_json::from_str(&registration_json).unwrap_or(serde_json::json!({}));
            for key in ["naver_name", "coupang_name", "coupang_display_name"] {
                let cur = reg[key].as_str().unwrap_or("").trim().to_string();
                if cur.is_empty() || cur == old_name.trim() {
                    reg[key] = serde_json::json!(new_name);
                }
            }
            serde_json::to_string(&reg).unwrap_or(registration_json)
        } else {
            registration_json
        }
    };
    db.execute(
        "UPDATE master_products SET name=?1, sku=?2, price=?3, stock=?4, image_url=?5,
         detail_html=?6, options=?7, registration=?8 WHERE id=?9",
        params![name.trim(), sku.trim(), price, stock, image_url.trim(), detail_html, options_json, registration_json, id],
    )
    .map_err(|e| {
        let m = e.to_string();
        if m.contains("UNIQUE") { "같은 SKU의 원본 상품이 이미 있습니다".to_string() } else { m }
    })?;
    Ok(())
}

/// 원본 상품 수동 등록 (마켓에서 가져오지 않고 직접 생성)
#[tauri::command]
fn add_master_product(
    state: State<AppState>,
    name: String,
    sku: String,
    price: i64,
    stock: i64,
    image_url: String,
    detail_html: String,
    options_json: Option<String>,
    registration_json: Option<String>,
) -> Result<i64, String> {
    let mut name = name.trim().to_string();
    let mut sku = sku.trim().to_string();
    // 이미지 중심 등록 허용: 이름/SKU가 비어 있으면 자동 생성 (편집기에서 수정 가능)
    if sku.is_empty() {
        sku = format!("SKU-{}", chrono::Local::now().format("%y%m%d%H%M%S%3f"));
    }
    if name.is_empty() {
        name = format!("원본상품 {}", sku);
    }
    let options = parse_options(&options_json.unwrap_or_default());
    let options_str = serde_json::to_string(&options).map_err(|e| e.to_string())?;
    let registration = parse_registration(&registration_json.unwrap_or_default());
    let registration_str = serde_json::to_string(&registration).map_err(|e| e.to_string())?;
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO master_products (name, sku, price, stock, image_url, detail_html, options, registration)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![name, sku, price.max(0), stock.max(0), image_url.trim(), detail_html, options_str, registration_str],
    )
    .map_err(|e| {
        let m = e.to_string();
        if m.contains("UNIQUE") { "같은 SKU의 원본 상품이 이미 있습니다".to_string() } else { m }
    })?;
    Ok(db.last_insert_rowid())
}

#[derive(Serialize)]
struct MasterPushResult {
    account_id: i64,
    market: String,
    label: String,
    ok: bool,
    message: String,
}

/// 계정별 판매가·할인가·재고를 원본 설정에 저장하고 해당 마켓에만 반영한다.
#[tauri::command]
async fn save_and_push_master_market_values(
    state: State<'_, AppState>,
    master_id: i64,
    account_id: i64,
    price: Option<i64>,
    sale_price: Option<i64>,
    stock: Option<i64>,
) -> Result<Vec<MasterPushResult>, String> {
    struct Target {
        market: String,
        label: String,
        market_sku: String,
        op_sku: String,
        creds: HashMap<String, String>,
    }
    if let Some(p) = price {
        if p < 10 {
            return Err("판매가는 10원 이상이어야 합니다".into());
        }
        let sale = sale_price.unwrap_or(0);
        if sale != 0 && (sale < 10 || sale >= p) {
            return Err("할인가는 0원이거나 판매가보다 작은 10원 이상이어야 합니다".into());
        }
    }
    if stock.is_some_and(|v| v < 0) {
        return Err("재고는 0개 이상이어야 합니다".into());
    }
    let target = {
        let db = lock_db(&state)?;
        let (market, label, market_sku, creds_raw, item_code, origin_no): (String, String, String, String, String, String) = db
            .query_row(
                "SELECT a.market, a.label, u.market_sku, a.credentials, u.item_code,
                        COALESCE((SELECT p.origin_no FROM products p WHERE p.account_id=u.account_id AND p.sku=u.market_sku), '')
                 FROM master_uploads u JOIN accounts a ON a.id=u.account_id
                 WHERE u.master_id=?1 AND u.account_id=?2 AND u.uploaded_at != '' AND a.connected=1",
                params![master_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .map_err(|_| "선택한 계정에 배포된 상품을 찾을 수 없습니다".to_string())?;
        let op_sku = if market == "쿠팡" && !item_code.trim().is_empty() {
            format!("vi-{}", item_code.trim())
        } else if market == "쿠팡" && !origin_no.trim().is_empty() {
            format!("sp-{}", origin_no.trim())
        } else if market == "스마트스토어" && !origin_no.trim().is_empty() {
            format!("op-{}", origin_no.trim())
        } else {
            market_sku.clone()
        };
        let registration_raw: String = db
            .query_row("SELECT registration FROM master_products WHERE id=?1", params![master_id], |r| r.get(0))
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        let mut registration = parse_registration(&registration_raw);
        let account_prefix = format!("account_{}", account_id);
        let market_prefix = if market == "스마트스토어" { "naver" } else { "coupang" };
        if let Some(v) = price {
            registration[format!("{}_price", account_prefix)] = serde_json::json!(v);
            registration[format!("{}_price", market_prefix)] = serde_json::json!(v);
        }
        if let Some(v) = sale_price {
            registration[format!("{}_sale_price", account_prefix)] = serde_json::json!(v);
            registration[format!("{}_sale_price", market_prefix)] = serde_json::json!(v);
        }
        if let Some(v) = stock {
            registration[format!("{}_stock", account_prefix)] = serde_json::json!(v);
        }
        db.execute(
            "UPDATE master_products SET registration=?1 WHERE id=?2",
            params![serde_json::to_string(&registration).map_err(|e| e.to_string())?, master_id],
        ).map_err(|e| e.to_string())?;
        Target {
            market,
            label,
            market_sku,
            op_sku,
            creds: serde_json::from_str(&creds_raw).unwrap_or_default(),
        }
    };
    let operation = if price.is_some() && stock.is_some() {
        "마켓 가격·재고 반영"
    } else if price.is_some() {
        "price"
    } else {
        "stock"
    };
    let mut messages = Vec::new();
    if let Some(p) = price {
        let sale = sale_price.unwrap_or(0);
        let price_sku = if target.market == "쿠팡" { target.market_sku.as_str() } else { target.op_sku.as_str() };
        match markets::push_prices(&target.market, &target.creds, price_sku, p, sale).await {
            Ok(message) => messages.push(message),
            Err(error) => {
                save_market_message(&state, master_id, account_id, operation, &error);
                return Err(error);
            }
        }
    }
    if let Some(s) = stock {
        match markets::push_stock(&target.market, &target.creds, &target.op_sku, s).await {
            Ok(message) => messages.push(message),
            Err(error) => {
                let message = if messages.is_empty() {
                    error
                } else {
                    format!("{} · 재고 반영 실패: {}", messages.join(" · "), error)
                };
                save_market_message(&state, master_id, account_id, operation, &message);
                return Err(message);
            }
        }
    }
    if let Ok(db) = lock_db(&state) {
        if let Some(p) = price {
            let effective = sale_price.filter(|v| *v > 0).unwrap_or(p);
            let _ = db.execute(
                "UPDATE products SET price=?1 WHERE account_id=?2 AND sku=?3",
                params![effective, account_id, target.market_sku],
            );
        }
        if let Some(s) = stock {
            let _ = db.execute(
                "UPDATE products SET stock=?1, status=?2 WHERE account_id=?3 AND sku=?4",
                params![s, stock_status(s), account_id, target.market_sku],
            );
        }
    }
    let message = messages.join(" · ");
    save_market_message(&state, master_id, account_id, operation, &message);
    Ok(vec![MasterPushResult {
        account_id,
        market: target.market,
        label: target.label,
        ok: true,
        message,
    }])
}

fn market_operation_label(mode: &str) -> &str {
    match mode {
        "stock" => "재고 반영",
        "price" => "판매가 반영",
        "stop" => "판매중지",
        "resume" => "판매재개",
        "delete" => "마켓 삭제",
        "stop_delete" => "판매중지 후 마켓 삭제",
        "status" => "상태확인",
        "refresh" => "마켓 재수집",
        "compare" => "실제 가격·재고 비교",
        "price_sync" => "실제 판매가 가져오기",
        "stock_sync" => "실제 재고 동기화",
        "update" => "가격·재고 순차 반영",
        "register" => "상품 등록",
        _ => mode,
    }
}

fn save_market_message_in_db(
    db: &Connection,
    master_id: i64,
    account_id: i64,
    operation: &str,
    raw_message: &str,
) -> Result<(), String> {
    db.execute(
        "INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at, message)
         VALUES (?3, ?4, '', '', '[' || datetime('now','localtime') || '] [' || ?1 || ']\n' || ?2)
         ON CONFLICT(master_id, account_id) DO UPDATE SET message = excluded.message",
        params![market_operation_label(operation), raw_message, master_id, account_id],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// 등록 성공 기록 (REG-004) — 마켓이 발급한 식별자와 등록 시각을 남긴다.
/// 실패 메시지는 `save_market_message_in_db`가 식별자를 건드리지 않고 message만 갱신한다.
fn save_upload_success_in_db(
    db: &Connection,
    master_id: i64,
    account_id: i64,
    market_sku: &str,
    raw_message: &str,
) -> Result<(), String> {
    db.execute(
        "INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at, message)
         VALUES (?1, ?2, ?3, datetime('now', 'localtime'), ?4)
         ON CONFLICT(master_id, account_id) DO UPDATE SET
             market_sku = excluded.market_sku, uploaded_at = excluded.uploaded_at,
             message = excluded.message",
        params![
            master_id,
            account_id,
            market_sku,
            format!(
                "[{}] [{}]\n{}",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
                market_operation_label("register"),
                raw_message
            )
        ],
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn save_market_message(
    state: &State<'_, AppState>,
    master_id: i64,
    account_id: i64,
    operation: &str,
    raw_message: &str,
) {
    if let Ok(db) = lock_db(state) {
        let _ = save_market_message_in_db(&db, master_id, account_id, operation, raw_message);
    }
}

#[cfg(test)]
mod market_message_tests {
    use super::*;

    fn test_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db::init_schema(&db).unwrap();
        db.execute("INSERT INTO businesses (id, name) VALUES (1, '사업자')", []).unwrap();
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (1, 1, '쿠팡', '테스트')",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock) VALUES (1, '상품', 'SKU-1', 1000, 1)",
            [],
        ).unwrap();
        db
    }

    #[test]
    fn failed_first_registration_creates_message_only_attempt() {
        let db = test_db();
        save_market_message_in_db(&db, 1, 1, "register", "API 원문 실패").unwrap();
        let (market_sku, uploaded_at, message): (String, String, String) = db.query_row(
            "SELECT market_sku, uploaded_at, message FROM master_uploads WHERE master_id=1 AND account_id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert!(market_sku.is_empty());
        assert!(uploaded_at.is_empty());
        assert!(message.contains("[상품 등록]\nAPI 원문 실패"));
    }

    #[test]
    fn later_failure_preserves_successful_upload_identity() {
        let db = test_db();
        db.execute(
            "INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at, message)
             VALUES (1, 1, 'MARKET-9', '2026-07-19 12:00:00', '성공')",
            [],
        ).unwrap();
        save_market_message_in_db(&db, 1, 1, "status", "API 상태 오류").unwrap();
        let (market_sku, uploaded_at, message): (String, String, String) = db.query_row(
            "SELECT market_sku, uploaded_at, message FROM master_uploads WHERE master_id=1 AND account_id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(market_sku, "MARKET-9");
        assert_eq!(uploaded_at, "2026-07-19 12:00:00");
        assert!(message.contains("[상태확인]\nAPI 상태 오류"));
    }

    /// UT-P0-009 (REG-004): 실패 → 재시도 성공 → 이후 실패 시퀀스에서
    /// 마켓 식별자와 등록 시각은 성공한 값 그대로 남고, 실패는 메시지만 갱신한다.
    #[test]
    fn retry_sequence_keeps_one_row_and_never_invents_an_upload_identity() {
        let db = test_db();
        let row = || -> (String, String, String) {
            db.query_row(
                "SELECT market_sku, uploaded_at, message FROM master_uploads
                 WHERE master_id=1 AND account_id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        let rows = || -> i64 {
            db.query_row("SELECT COUNT(*) FROM master_uploads", [], |r| r.get(0))
                .unwrap()
        };

        // 1) 첫 등록 실패 — 식별자를 만들어내지 않는다
        save_market_message_in_db(&db, 1, 1, "register", "카테고리 오류").unwrap();
        let (sku, at, msg) = row();
        assert!(sku.is_empty() && at.is_empty());
        assert!(msg.contains("카테고리 오류"));
        assert_eq!(rows(), 1);

        // 2) 재시도 성공 — 실제 발급 식별자와 등록 시각이 기록된다
        save_upload_success_in_db(&db, 1, 1, "COUPANG-777", "등록 완료").unwrap();
        let (sku, at, msg) = row();
        assert_eq!(sku, "COUPANG-777");
        assert!(!at.is_empty());
        assert!(msg.contains("[상품 등록]\n등록 완료"));
        assert_eq!(rows(), 1, "재시도가 중복 행을 만들지 않는다");

        // 3) 이후 상태확인 실패 — 성공 식별자는 불변, 메시지만 실패로 갱신
        let uploaded_at_after_success = at;
        save_market_message_in_db(&db, 1, 1, "status", "일시적 API 오류").unwrap();
        let (sku, at, msg) = row();
        assert_eq!(sku, "COUPANG-777");
        assert_eq!(at, uploaded_at_after_success);
        assert!(msg.contains("[상태확인]\n일시적 API 오류"));
        assert_eq!(rows(), 1);

        // 4) 다른 계정의 실패는 이 계정 기록에 영향을 주지 않는다
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (2, 1, '스마트스토어', '두번째')",
            [],
        )
        .unwrap();
        save_market_message_in_db(&db, 1, 2, "register", "다른 계정 실패").unwrap();
        assert_eq!(row().0, "COUPANG-777");
        assert_eq!(rows(), 2);
        let other: String = db
            .query_row(
                "SELECT market_sku FROM master_uploads WHERE account_id=2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(other.is_empty(), "실패한 계정에는 식별자가 없어야 한다");
    }
}

/// 원본 상품의 가격/재고/판매상태를 배포된 계정에 반영.
/// account_id가 Some이면 그 계정만, None이면 배포된 전체 계정.
/// mode: "stock" | "stock_sync" | "price" | "stop" | "resume" | "delete" | "stop_delete"(판매중지 성공 후 삭제)
#[tauri::command]
async fn push_master_to_accounts(
    state: State<'_, AppState>,
    master_id: i64,
    account_id: Option<i64>,
    mode: String,
    // 가격/재고 모달에서 계정별로 직접 지정한 값. 없으면 기존 원본/마켓별 지정값을 사용한다.
    override_value: Option<i64>,
) -> Result<Vec<MasterPushResult>, String> {
    struct Target {
        account_id: i64,
        market: String,
        label: String,
        /// 마켓이 발급한 상품 식별자 (삭제·로컬 동기화용)
        market_sku: String,
        /// 재고/가격/판매상태 조작용 식별자 — 쿠팡은 저장된 vendorItemId(vi-) 우선
        op_sku: String,
        creds: HashMap<String, String>,
    }
    let (stock, price, registration, targets): (i64, i64, serde_json::Value, Vec<Target>) = {
        let db = lock_db(&state)?;
        let (stock, price, registration_raw): (i64, i64, String) = db
            .query_row(
                "SELECT stock, price, registration FROM master_products WHERE id = ?1",
                params![master_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        let registration = parse_registration(&registration_raw);
        let mut stmt = db
            .prepare(
                "SELECT u.account_id, a.market, a.label, u.market_sku, a.credentials, u.item_code,
                        COALESCE((SELECT p.origin_no FROM products p
                                  WHERE p.account_id=u.account_id AND p.sku=u.market_sku), '')
                 FROM master_uploads u JOIN accounts a ON a.id = u.account_id
                 WHERE u.master_id = ?1 AND u.uploaded_at != '' AND a.connected = 1
                   AND (?2 IS NULL OR u.account_id = ?2)",
            )
            .map_err(|e| e.to_string())?;
        let targets = stmt
            .query_map(params![master_id, account_id], |r| {
                let creds_json: String = r.get(4)?;
                let market: String = r.get(1)?;
                let market_sku: String = r.get(3)?;
                let item_code: String = r.get(5)?;
                let origin_no: String = r.get(6)?;
                let op_sku = if market == "쿠팡" && !item_code.trim().is_empty() {
                    format!("vi-{}", item_code.trim())
                } else if market == "쿠팡" && !origin_no.trim().is_empty() {
                    format!("sp-{}", origin_no.trim())
                } else if market == "스마트스토어" && !origin_no.trim().is_empty() {
                    format!("op-{}", origin_no.trim())
                } else {
                    market_sku.clone()
                };
                Ok(Target {
                    account_id: r.get(0)?,
                    market,
                    label: r.get(2)?,
                    market_sku,
                    op_sku,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        (stock, price, registration, targets)
    };
    if targets.is_empty() {
        return Err("반영할 배포 계정이 없습니다 (연동 중 + 배포된 계정만 반영됩니다)".into());
    }

    let mut results = Vec::new();
    for t in targets {
        // 마켓별 지정가(naver_price/coupang_price)가 있으면 그 값, 없으면 원본 판매가
        let market_price = {
            let prefix = match t.market.as_str() {
                "스마트스토어" => "naver",
                "쿠팡" => "coupang",
                _ => "",
            };
            registration_number(&registration, &format!("{}_price", prefix))
                .filter(|p| *p > 0)
                .unwrap_or(price)
        };
        let applied_stock = override_value.unwrap_or(stock).max(0);
        let applied_price = override_value.filter(|v| *v > 0).unwrap_or(market_price);
        // 쿠팡은 승인 후 발급되는 vendorItemId가 있어야 조작 가능 — 코드 미저장 시 상태확인을 자동 선행해
        // 승인 완료+코드 발급이면 저장 후 진행, 승인 진행 중이면 그 사유로 중단한다
        let mut coupang_gate: Option<Result<(), String>> = None;
        if t.market == "쿠팡"
            && matches!(mode.as_str(), "stock" | "stock_sync" | "price" | "stop" | "resume" | "delete" | "stop_delete")
            && t.op_sku.starts_with("sp-")
        {
            let gate = match markets::coupang::product_status(&t.creds, t.op_sku.trim_start_matches("sp-")).await
            {
                // 로켓그로스 상품은 셀러 API로 조작·삭제 불가 — 모든 모드를 명확히 차단한다
                Ok((st, _)) if st.contains("로켓") => {
                    if let Ok(db) = lock_db(&state) {
                        let _ = db.execute(
                            "UPDATE master_uploads SET last_status = ?1, last_status_at = datetime('now','localtime')
                             WHERE master_id = ?2 AND account_id = ?3",
                            params![st, master_id, t.account_id],
                        );
                    }
                    Err(markets::coupang::ROCKET_BLOCK_MSG.to_string())
                }
                Ok((st, code)) => match code {
                    Some(c) => {
                        if let Ok(db) = lock_db(&state) {
                            let _ = db.execute(
                                "UPDATE master_uploads SET item_code = ?1, last_status = ?2, last_status_at = datetime('now','localtime')
                                 WHERE master_id = ?3 AND account_id = ?4",
                                params![c, st, master_id, t.account_id],
                            );
                        }
                        Ok(())
                    }
                    // 조작코드 미발급: 재고/가격/판매상태 변경은 불가하나, 단독 삭제(delete)는 승인 전 상품도 허용한다
                    None if mode == "delete" => Ok(()),
                    None => Err(format!(
                        "쿠팡 승인 진행 중({}) — 승인 완료 뒤 상태확인을 실행하면 조작이 열립니다",
                        st
                    )),
                },
                Err(e) => Err(format!("쿠팡 상태확인 실패: {}", e)),
            };
            coupang_gate = Some(gate);
        }
        let run = match coupang_gate {
            Some(Err(e)) => Err(e),
            _ => match mode.as_str() {
                "stock" | "stock_sync" => markets::push_stock(&t.market, &t.creds, &t.op_sku, applied_stock).await,
                "price" => markets::push_price(&t.market, &t.creds, &t.op_sku, applied_price).await,
                "stop" => markets::set_selling(&t.market, &t.creds, &t.op_sku, false).await,
                "resume" => markets::set_selling(&t.market, &t.creds, &t.op_sku, true).await,
                "delete" => markets::delete_listing(&t.market, &t.creds, &t.market_sku).await,
                "stop_delete" => match markets::set_selling(&t.market, &t.creds, &t.op_sku, false).await {
                    Ok(stop_msg) => markets::delete_listing(&t.market, &t.creds, &t.market_sku)
                        .await
                        .map(|delete_msg| format!("{} · {}", stop_msg, delete_msg)),
                    Err(e) => Err(format!("판매중지 실패로 삭제하지 않음: {}", e)),
                },
                other => Err(format!("알 수 없는 모드: {}", other)),
            },
        };
        // 로컬 products에도 동기화 (계정+SKU 매칭)
        if run.is_ok() {
            if let Ok(db) = lock_db(&state) {
                match mode.as_str() {
                    "price" => {
                        let _ = db.execute(
                            "UPDATE products SET price = ?1 WHERE account_id = ?2 AND sku = ?3",
                            params![applied_price, t.account_id, t.market_sku],
                        );
                    }
                    "delete" | "stop_delete" => {
                        // 마켓에서 지웠으니 로컬 복사본·업로드 연결도 정리
                        let _ = db.execute(
                            "DELETE FROM products WHERE account_id = ?1 AND sku = ?2",
                            params![t.account_id, t.market_sku],
                        );
                        let _ = db.execute(
                            "UPDATE master_uploads SET uploaded_at = '', last_status = '삭제됨',
                                 last_status_at = datetime('now','localtime')
                             WHERE master_id = ?1 AND account_id = ?2",
                            params![master_id, t.account_id],
                        );
                    }
                    _ => {
                        let status = match mode.as_str() {
                            "stop" => "판매중지".to_string(),
                            _ => stock_status(applied_stock).to_string(),
                        };
                        let _ = db.execute(
                            "UPDATE products SET stock = ?1, status = ?2 WHERE account_id = ?3 AND sku = ?4",
                            params![applied_stock, status, t.account_id, t.market_sku],
                        );
                        let _ = db.execute(
                            "UPDATE master_uploads SET last_status = ?1, last_status_at = datetime('now','localtime')
                             WHERE master_id = ?2 AND account_id = ?3",
                            params![status, master_id, t.account_id],
                        );
                    }
                }
            }
        }
        let ok = run.is_ok();
        let message = run.unwrap_or_else(|e| e);
        save_market_message(&state, master_id, t.account_id, &mode, &message);
        results.push(MasterPushResult {
            account_id: t.account_id,
            market: t.market,
            label: t.label,
            ok,
            message,
        });
    }
    Ok(results)
}

/// 마켓상품(로컬 복사본) 삭제 — 마켓 쪽 상품은 건드리지 않는다
#[tauri::command]
fn delete_product(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM products WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn delete_master_product(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM master_products WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 원본 상품의 상세페이지 이미지 목록 설정 — 배포 시 순서대로 <img> HTML로 조립된다
#[tauri::command]
fn set_master_detail_images(
    state: State<AppState>,
    id: i64,
    images: Vec<String>,
) -> Result<(), String> {
    if images.len() > 20 {
        return Err("상세 이미지는 최대 20장까지 등록할 수 있습니다".into());
    }
    let db = lock_db(&state)?;
    db.execute(
        "UPDATE master_products SET detail_images = ?1 WHERE id = ?2",
        params![serde_json::to_string(&images).map_err(|e| e.to_string())?, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn extract_master_detail_images(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
) -> Result<serde_json::Value, String> {
    let html: String = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT detail_html FROM master_products WHERE id = ?1",
            params![master_id],
            |r| r.get(0),
        )
        .map_err(|_| "원본상품을 찾을 수 없습니다".to_string())?
    };
    let urls = detail_html::extract_img_srcs(&html);
    if urls.is_empty() {
        return Err("상세 HTML에서 http/https 이미지를 찾지 못했습니다".into());
    }

    let mut imported = Vec::new();
    let mut failed = Vec::new();
    for url in urls.iter().take(20) {
        match download_image_to_library(&app, &state, url).await {
            Ok(name) => imported.push(serde_json::json!({ "url": url, "name": name })),
            Err(error) => failed.push(serde_json::json!({ "url": url, "error": error })),
        }
    }
    if imported.is_empty() {
        return Err(format!("상세 이미지 {}장을 모두 가져오지 못했습니다", failed.len()));
    }
    // HTML과 detail_images는 수정하지 않는다. 편집본을 적용할 때만 UI가 원래 src를 새 URL로 치환한다.
    Ok(serde_json::json!({
        "imported": imported, "failed": failed,
        "skipped": urls.len().saturating_sub(20), "html_unchanged": true
    }))
}

/// 공통 상세 이미지 프레임 — 배포 시 상세페이지 상단/하단에 자동으로 붙는 이미지 설정
#[derive(Serialize)]
struct DetailFrame {
    scope: String,
    ref_id: i64,
    top_images: Vec<String>,
    bottom_images: Vec<String>,
}

#[tauri::command]
fn list_detail_frames(state: State<AppState>) -> Result<Vec<DetailFrame>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare("SELECT scope, ref_id, top_images, bottom_images FROM detail_frames")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(DetailFrame {
                scope: r.get(0)?,
                ref_id: r.get(1)?,
                top_images: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
                bottom_images: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

#[tauri::command]
fn set_detail_frame(
    state: State<AppState>,
    scope: String,
    ref_id: i64,
    top_images: Vec<String>,
    bottom_images: Vec<String>,
) -> Result<(), String> {
    if !["global", "business", "account"].contains(&scope.as_str()) {
        return Err("잘못된 적용 범위입니다".into());
    }
    if top_images.len() > 10 || bottom_images.len() > 10 {
        return Err("공통 이미지는 상단/하단 각각 최대 10장입니다".into());
    }
    let db = lock_db(&state)?;
    if top_images.is_empty() && bottom_images.is_empty() {
        db.execute(
            "DELETE FROM detail_frames WHERE scope = ?1 AND ref_id = ?2",
            params![scope, ref_id],
        )
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    db.execute(
        "INSERT INTO detail_frames (scope, ref_id, top_images, bottom_images) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(scope, ref_id) DO UPDATE SET top_images = ?3, bottom_images = ?4",
        params![
            scope,
            ref_id,
            serde_json::to_string(&top_images).map_err(|e| e.to_string())?,
            serde_json::to_string(&bottom_images).map_err(|e| e.to_string())?
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 계정 기준 공통 프레임 해석 — 상단/하단 각각 계정 > 사업자 > 전체 순 폴백
fn resolve_detail_frame(
    db: &rusqlite::Connection,
    account_id: i64,
) -> (Vec<String>, Vec<String>) {
    let business_id: i64 = db
        .query_row(
            "SELECT business_id FROM accounts WHERE id = ?1",
            params![account_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let get = |scope: &str, rid: i64| -> Option<(Vec<String>, Vec<String>)> {
        db.query_row(
            "SELECT top_images, bottom_images FROM detail_frames WHERE scope = ?1 AND ref_id = ?2",
            params![scope, rid],
            |r| {
                Ok((
                    serde_json::from_str(&r.get::<_, String>(0)?).unwrap_or_default(),
                    serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                ))
            },
        )
        .ok()
    };
    let mut top: Vec<String> = Vec::new();
    let mut bottom: Vec<String> = Vec::new();
    for frame in [
        get("account", account_id),
        get("business", business_id),
        get("global", 0),
    ]
    .into_iter()
    .flatten()
    {
        if top.is_empty() && !frame.0.is_empty() {
            top = frame.0;
        }
        if bottom.is_empty() && !frame.1.is_empty() {
            bottom = frame.1;
        }
    }
    (top, bottom)
}

/// 원본 상품의 로컬 이미지 목록 설정 (최대 10장, 첫 장=대표)
#[tauri::command]
fn set_master_images(
    state: State<AppState>,
    id: i64,
    images: Vec<String>,
) -> Result<(), String> {
    if images.len() > 10 {
        return Err("이미지는 대표 포함 최대 10장까지 등록할 수 있습니다".into());
    }
    let db = lock_db(&state)?;
    let n = db
        .execute(
            "UPDATE master_products SET local_images = ?1 WHERE id = ?2",
            params![serde_json::to_string(&images).map_err(|e| e.to_string())?, id],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("원본 상품을 찾을 수 없습니다".into());
    }
    Ok(())
}

/// 로컬 이미지를 공개 URL로 변환해 listing에 반영.
/// 파일명→URL 캐시(published_urls)를 먼저 쓰고, 없는 파일만 네이버 이미지 저장소에 업로드 후 캐시 갱신.
/// 로컬 이미지가 없으면 기존 image_url/additional_images(URL 입력값)를 그대로 둔다.
async fn ensure_master_image_urls(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    master_id: i64,
    target_account_id: i64,
    listing: &mut markets::NewListing,
) -> Result<(), String> {
    let (local_images, detail_images, mut cache, registration): (
        Vec<String>,
        Vec<String>,
        HashMap<String, String>,
        serde_json::Value,
    ) = {
        let db = lock_db(state)?;
        db.query_row(
            "SELECT local_images, detail_images, published_urls, registration FROM master_products WHERE id = ?1",
            params![master_id],
            |r| {
                let li: String = r.get(0)?;
                let di: String = r.get(1)?;
                let pu: String = r.get(2)?;
                let reg: String = r.get(3)?;
                Ok((
                    serde_json::from_str(&li).unwrap_or_default(),
                    serde_json::from_str(&di).unwrap_or_default(),
                    serde_json::from_str(&pu).unwrap_or_default(),
                    parse_registration(&reg),
                ))
            },
        )
        .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?
    };
    // 공통 상세 프레임 (상단/하단) — 계정 > 사업자 > 전체 순 폴백.
    // 상품별 미적용 설정(detail_frame_top/bottom = "N")이 있으면 뺀다
    let (mut frame_top, mut frame_bottom) = {
        let db = lock_db(state)?;
        resolve_detail_frame(&db, target_account_id)
    };
    if registration_string(&registration, "detail_frame_top") == "N" {
        frame_top = Vec::new();
    }
    if registration_string(&registration, "detail_frame_bottom") == "N" {
        frame_bottom = Vec::new();
    }
    // 수집 상품(보관함 이미지 없음)이라도 원격 썸네일이 있으면 규격 변환을 위해 계속 진행한다
    let has_remote_thumbs = listing.image_url.trim().starts_with("http")
        || listing.additional_images.iter().any(|u| u.trim().starts_with("http"));
    if local_images.is_empty() && detail_images.is_empty() && frame_top.is_empty() && frame_bottom.is_empty() && !has_remote_thumbs {
        return Ok(());
    }

    let mut cache_dirty = false;
    let mut resolve = Vec::new();
    for name in local_images.iter().take(10).chain(detail_images.iter().take(20)) {
        resolve.push(name.clone());
    }
    for name in resolve {
        if cache.contains_key(&name) {
            continue;
        }
        // 전역 캐시 → R2 → 네이버 순으로 발행 (import 시 이미 올라갔다면 즉시 반환)
        let url = publish_local_image(app, state, &name)
            .await
            .map_err(|e| format!("{} 업로드 실패: {}", name, e))?;
        cache.insert(name.clone(), url);
        cache_dirty = true;
    }
    if cache_dirty {
        let db = lock_db(state)?;
        db.execute(
            "UPDATE master_products SET published_urls = ?1 WHERE id = ?2",
            params![serde_json::to_string(&cache).map_err(|e| e.to_string())?, master_id],
        )
        .map_err(|e| e.to_string())?;
    }
    // 공통 프레임 이미지는 여러 상품이 공유하므로 전역 캐시(publish_local_image 내부)로만 발행
    let mut frame_top_urls = Vec::new();
    for name in frame_top.iter().take(10) {
        let url = publish_local_image(app, state, name)
            .await
            .map_err(|e| format!("공통 상단 이미지 {} 업로드 실패: {}", name, e))?;
        frame_top_urls.push(url);
    }
    let mut frame_bottom_urls = Vec::new();
    for name in frame_bottom.iter().take(10) {
        let url = publish_local_image(app, state, name)
            .await
            .map_err(|e| format!("공통 하단 이미지 {} 업로드 실패: {}", name, e))?;
        frame_bottom_urls.push(url);
    }
    // 썸네일: 첫 장=대표, 나머지=추가 이미지 — 마켓 권장 규격 1000×1000 정사각(흰 여백)으로 발행.
    // 변환·발행 실패 시 원본 URL로 폴백해 배포가 막히지 않게 한다. 상세 이미지는 원본 그대로.
    let mut thumb_urls: Vec<String> = Vec::new();
    for n in local_images.iter().take(10) {
        match publish_square_thumb(app, state, n).await {
            Ok(u) => thumb_urls.push(u),
            Err(_) => {
                if let Some(u) = cache.get(n) {
                    thumb_urls.push(u.clone());
                }
            }
        }
    }
    if thumb_urls.is_empty() && has_remote_thumbs {
        // 보관함 이미지가 없는 수집 상품: 원격 썸네일(대표+추가)도 내려받아 같은 규격
        // (1000×1000, 비율 유지 축소 + 흰 여백 중앙 배치)으로 발행한다.
        // 원본 비율 그대로 올리면 마켓 목록/썸네일에서 상하좌우가 잘려 보인다.
        // 변환·발행 실패 시 원본 URL 폴백으로 배포는 막지 않는다.
        let mut remote: Vec<String> = Vec::new();
        if listing.image_url.trim().starts_with("http") {
            remote.push(listing.image_url.trim().to_string());
        }
        remote.extend(
            listing
                .additional_images
                .iter()
                .map(|u| u.trim().to_string())
                .filter(|u| u.starts_with("http")),
        );
        for u in remote.into_iter().take(10) {
            let squared = match download_image_to_library(app, state, &u).await {
                Ok(n) => publish_square_thumb(app, state, &n).await.ok(),
                Err(_) => None,
            };
            thumb_urls.push(squared.unwrap_or(u));
        }
    }
    if !thumb_urls.is_empty() {
        listing.image_url = thumb_urls[0].clone();
        listing.additional_images = thumb_urls.into_iter().skip(1).collect();
    }
    // 상세페이지 조립: 공통 상단 + 상세 이미지 → 텍스트(detail_html) → 공통 하단(배송안내류는 맨 아래)
    let img_block = |urls: &[String]| -> String {
        if urls.is_empty() {
            return String::new();
        }
        let imgs: String = urls
            .iter()
            .map(|u| format!(r#"<img src="{}" style="max-width:100%;display:block;margin:0 auto" />"#, u))
            .collect::<Vec<_>>()
            .join("\n");
        format!("<div style=\"text-align:center\">{}</div>", imgs)
    };
    let body_urls: Vec<String> = frame_top_urls
        .into_iter()
        .chain(detail_images.iter().take(20).filter_map(|n| cache.get(n).cloned()))
        .collect();
    // 상세 텍스트: 불필요 태그 제거·센터정렬 후 외부 이미지는 전부 내 R2 주소로 치환 (R2 미설정 시 주소는 그대로)
    let text_part = {
        let cleaned = detail_html::clean(listing.detail_html.trim());
        let (mirrored, _converted, _failed) = mirror_html_images(app, state, &cleaned).await;
        mirrored
    };
    let parts: Vec<String> = [img_block(&body_urls), text_part, img_block(&frame_bottom_urls)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
    listing.detail_html = parts.join("\n");
    Ok(())
}

/// 업로드 전문 미리보기 — 원본상품을 실제 등록과 같은 규칙으로 마켓 payload로 구성하고
/// 마켓 API 규격 기준으로 검증한다. 네트워크 호출 없음 (이미지 업로드·자동조회 값은 자리표시자).
#[tauri::command]
fn preview_market_payload(
    state: State<AppState>,
    master_id: i64,
    market: String,
) -> Result<serde_json::Value, String> {
    let (mut listing, registration, mut creds, account_label, account_id, uploaded_sku) = {
        let db = lock_db(&state)?;
        let (listing0, registration, options_raw) = db
            .query_row(
                "SELECT name, sku, price, stock, image_url, detail_html, options, registration
                 FROM master_products WHERE id = ?1",
                params![master_id],
                |r| {
                    let options_raw: String = r.get(6)?;
                    let registration_raw: String = r.get(7)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        options_raw,
                        registration_raw,
                    ))
                },
            )
            .map(|(name, sku, price, stock, image_url, detail_html, options_raw, registration_raw)| {
                let registration = parse_registration(&registration_raw);
                let listing = markets::NewListing {
                    name, sku, price, stock, image_url, detail_html,
                    brand: registration_string(&registration, "brand"),
                    manufacturer: registration_string(&registration, "manufacturer"),
                    keywords: registration_list(&registration, "keywords", 20),
                    additional_images: registration_list(&registration, "additional_images", 9),
                    option_groups: vec![],
                    option_combos: vec![],
                    sale_price: 0,
                };
                (listing, registration, options_raw)
            })
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        // 계정: 상품 맨 위 [업로드 대상]에서 지정한 계정 우선 → 없으면 해당 마켓의 연결 계정
        let target_key = if market == "쿠팡" {
            "target_coupang_account_id"
        } else {
            "target_naver_account_id"
        };
        let target_id = registration_number(&registration, target_key).unwrap_or(0);
        let mut acc: Option<(i64, String, String)> = if target_id > 0 {
            db.query_row(
                "SELECT id, label, credentials FROM accounts WHERE id = ?1 AND market = ?2",
                params![target_id, market],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok()
        } else {
            None
        };
        if acc.is_none() {
            acc = db
                .query_row(
                    "SELECT id, label, credentials FROM accounts WHERE market = ?1
                     ORDER BY connected DESC, id LIMIT 1",
                    params![market],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .ok();
        }
        let (acc_id, label, creds_json) =
            acc.unwrap_or_else(|| (0, "(계정 없음 — 마켓연동에서 추가)".into(), "{}".into()));
        // 이 계정으로 업로드한 이력 — 있으면 프론트가 [업데이트] 버튼을 보여준다
        let uploaded_sku: Option<String> = if acc_id > 0 {
            db.query_row(
                "SELECT market_sku FROM master_uploads
                 WHERE master_id = ?1 AND account_id = ?2 AND uploaded_at != ''",
                params![master_id, acc_id],
                |r| r.get(0),
            )
            .ok()
        } else {
            None
        };
        let creds: HashMap<String, String> = serde_json::from_str(&creds_json).unwrap_or_default();
        let mut listing = listing0;
        let options_v = parse_options(&options_raw);
        listing.option_groups = options_to_listing(&options_v, &market);
        listing.option_combos = options_to_combos(&options_v, &market);
        // 로컬 썸네일이 있으면 배포 시 자동 발행되므로 자리표시자로 채워 '이미지 없음' 오탐을 막는다
        if listing.image_url.trim().is_empty() {
            let local: String = db
                .query_row(
                    "SELECT local_images FROM master_products WHERE id = ?1",
                    params![master_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            let has_local = serde_json::from_str::<Vec<String>>(&local)
                .map(|v| !v.is_empty())
                .unwrap_or(false);
            if has_local {
                listing.image_url = "(배포 시 로컬 썸네일 1000×1000 정사각으로 자동 발행)".into();
            }
        }
        (listing, registration, creds, label, acc_id, uploaded_sku)
    };
    // 검색 키워드: 마켓별 입력 우선 (register_master_to_market과 동일 규칙)
    let market_kw = registration_list(
        &registration,
        if market == "쿠팡" { "coupang_keywords" } else { "naver_keywords" },
        20,
    );
    if !market_kw.is_empty() {
        listing.keywords = market_kw;
    }
    apply_registration_profile(&mut listing, &market, &mut creds, &registration);
    let (payload, issues) = match market.as_str() {
        "스마트스토어" => {
            let p = markets::naver::preview_register_payload(&creds, &listing);
            let i = markets::naver::validate_register_payload(&p);
            (p, i)
        }
        "쿠팡" => {
            let p = markets::coupang::preview_register_payload(&creds, &listing);
            let i = markets::coupang::validate_register_payload(&p);
            (p, i)
        }
        m => return Err(format!("지원하지 않는 마켓: {}", m)),
    };
    Ok(serde_json::json!({
        "market": market,
        "account": account_label,
        "account_id": account_id,
        "uploaded_sku": uploaded_sku,
        "payload": payload,
        "issues": issues,
        "note": "상세페이지·이미지는 배포 시 공개 URL로 변환·조립되어 최종 반영됩니다"
    }))
}

/// 업로드 이력이 있는 마켓 상품에 현재 판매가·재고를 반영 (부분 업데이트).
/// 상세·옵션 등 전체 수정은 재업로드 또는 마켓 판매자센터에서.
#[tauri::command]
async fn update_master_on_market(
    state: State<'_, AppState>,
    master_id: i64,
    account_id: i64,
) -> Result<String, String> {
    let (market, creds, market_sku, mut listing, registration) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let (market_sku, item_code): (String, String) = db
            .query_row(
                "SELECT market_sku, item_code FROM master_uploads
                 WHERE master_id = ?1 AND account_id = ?2 AND uploaded_at != ''",
                params![master_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "이 계정으로 업로드한 이력이 없습니다 — 먼저 업로드하세요".to_string())?;
        // 쿠팡: 승인 확인으로 저장한 vendorItemId가 있으면 그것으로 조작 (조회 생략·정확)
        let market_sku = if market == "쿠팡" && !item_code.trim().is_empty() {
            format!("vi-{}", item_code.trim())
        } else {
            market_sku
        };
        let (listing, registration) = db
            .query_row(
                "SELECT name, sku, price, stock, registration FROM master_products WHERE id = ?1",
                params![master_id],
                |r| {
                    let registration_raw: String = r.get(4)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        registration_raw,
                    ))
                },
            )
            .map(|(name, sku, price, stock, registration_raw)| {
                let registration = parse_registration(&registration_raw);
                let listing = markets::NewListing {
                    name, sku, price, stock,
                    image_url: String::new(),
                    detail_html: String::new(),
                    brand: String::new(),
                    manufacturer: String::new(),
                    keywords: vec![],
                    additional_images: vec![],
                    option_groups: vec![],
                    option_combos: vec![],
                    sale_price: 0,
                };
                (listing, registration)
            })
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> = serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds, market_sku, listing, registration)
    };
    // 마켓별 가격·할인율 규칙을 배포와 동일하게 적용
    let mut creds = creds;
    apply_registration_profile(&mut listing, &market, &mut creds, &registration);
    let price_msg = match markets::push_price(&market, &creds, &market_sku, listing.price).await {
        Ok(message) => message,
        Err(error) => {
            save_market_message(&state, master_id, account_id, "update", &error);
            return Err(error);
        }
    };
    let stock_msg = match markets::push_stock(&market, &creds, &market_sku, listing.stock.max(0)).await {
        Ok(message) => message,
        Err(error) => {
            let message = format!("{} · 재고 반영 실패: {}", price_msg, error);
            save_market_message(&state, master_id, account_id, "update", &message);
            return Err(message);
        }
    };
    let message = format!(
        "{} 업데이트 완료 — 판매가 {}원·재고 {}개 (SKU {}) · {} · {} · 상세·옵션 전체 수정은 재업로드 또는 판매자센터에서",
        market, listing.price, listing.stock.max(0), market_sku, price_msg, stock_msg
    );
    save_market_message(&state, master_id, account_id, "update", &message);
    Ok(message)
}

/// 기존 마켓 상품 전체 수정 반영 — 상세페이지·옵션·이미지까지 원본 기준으로 PUT한다.
/// 가격·재고만 미는 update_master_on_market과 달리 등록 전문을 다시 만들어 보낸다.
/// 쿠팡은 수정도 승인 절차를 거치므로 반영까지 시간이 걸린다.
#[tauri::command]
async fn update_master_listing_on_market(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
    account_id: i64,
) -> Result<String, String> {
    let (mut listing, market, mut creds, registration, market_sku) = {
        let db = lock_db(&state)?;
        let (listing0, registration, options_raw) = db
            .query_row(
                "SELECT name, sku, price, stock, image_url, detail_html, options, registration
                 FROM master_products WHERE id = ?1",
                params![master_id],
                |r| {
                    let options_raw: String = r.get(6)?;
                    let registration_raw: String = r.get(7)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        options_raw,
                        registration_raw,
                    ))
                },
            )
            .map(|(name, sku, price, stock, image_url, detail_html, options_raw, registration_raw)| {
                let registration = parse_registration(&registration_raw);
                let listing = markets::NewListing {
                    name, sku, price, stock, image_url, detail_html,
                    brand: registration_string(&registration, "brand"),
                    manufacturer: registration_string(&registration, "manufacturer"),
                    keywords: registration_list(&registration, "keywords", 20),
                    additional_images: registration_list(&registration, "additional_images", 9),
                    option_groups: vec![],
                    option_combos: vec![],
                    sale_price: 0,
                };
                (listing, registration, options_raw)
            })
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let market_sku: String = db
            .query_row(
                "SELECT market_sku FROM master_uploads
                 WHERE master_id = ?1 AND account_id = ?2 AND uploaded_at != ''",
                params![master_id, account_id],
                |r| r.get(0),
            )
            .map_err(|_| "이 계정으로 업로드한 이력이 없습니다 — 먼저 업로드하세요".to_string())?;
        let creds: HashMap<String, String> = serde_json::from_str(&creds_json).unwrap_or_default();
        let mut listing = listing0;
        let options_v = parse_options(&options_raw);
        listing.option_groups = options_to_listing(&options_v, &market);
        listing.option_combos = options_to_combos(&options_v, &market);
        (listing, market, creds, registration, market_sku)
    };
    let market_kw = registration_list(
        &registration,
        if market == "쿠팡" { "coupang_keywords" } else { "naver_keywords" },
        20,
    );
    if !market_kw.is_empty() {
        listing.keywords = market_kw;
    }
    if let Err(error) = ensure_master_image_urls(&app, &state, master_id, account_id, &mut listing).await {
        save_market_message(&state, master_id, account_id, "update", &error);
        return Err(error);
    }
    apply_registration_profile(&mut listing, &market, &mut creds, &registration);
    let message = match markets::update_listing(&market, &creds, &market_sku, &listing).await {
        Ok(message) => message,
        Err(error) => {
            save_market_message(&state, master_id, account_id, "update", &error);
            return Err(error);
        }
    };
    // 로컬 복사본도 원본 기준으로 동기화
    {
        let db = lock_db(&state)?;
        let _ = db.execute(
            "UPDATE products SET name = ?1, price = ?2, stock = ?3, detail_html = ?4
             WHERE account_id = ?5 AND sku = ?6",
            params![listing.name, listing.price, listing.stock.max(0), listing.detail_html, account_id, market_sku],
        );
        let _ = db.execute(
            "UPDATE master_uploads SET last_status_at = datetime('now','localtime')
             WHERE master_id = ?1 AND account_id = ?2",
            params![master_id, account_id],
        );
    }
    save_market_message(&state, master_id, account_id, "update", &message);
    Ok(message)
}

/// 원본상품 ↔ 마켓상품(수집 복사본) 차이 비교 — 로컬(원본)이 기준.
/// 상품수집으로 갱신된 로컬 복사본과 비교하므로 네트워크 호출이 없다.
/// 반환: 계정별 {account_id, market, label, diffs:[{field, local, market}]}
#[tauri::command]
fn compare_master_with_market(
    state: State<AppState>,
    master_id: i64,
) -> Result<Vec<serde_json::Value>, String> {
    let db = lock_db(&state)?;
    let (m_price, m_stock, registration_raw): (i64, i64, String) = db
        .query_row(
            "SELECT price, stock, registration FROM master_products WHERE id = ?1",
            params![master_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
    let registration = parse_registration(&registration_raw);
    let mut stmt = db
        .prepare(
            "SELECT u.account_id, a.market, a.label, u.market_sku,
                    p.price, p.stock, p.status
             FROM master_uploads u
             JOIN accounts a ON a.id = u.account_id
             LEFT JOIN products p ON p.account_id = u.account_id AND p.sku = u.market_sku
             WHERE u.master_id = ?1 AND u.uploaded_at != ''",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(i64, String, String, String, Option<i64>, Option<i64>, Option<String>)> = stmt
        .query_map(params![master_id], |r| {
            Ok((
                r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?,
                r.get(4).ok(), r.get(5).ok(), r.get(6).ok(),
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (acc_id, market, label, market_sku, p_price, p_stock, p_status) in rows {
        // 로컬 기준가: 마켓별 지정가 우선 (배포 규칙과 동일)
        let prefix = if market == "쿠팡" { "coupang" } else { "naver" };
        let local_price = registration_number(&registration, &format!("{}_price", prefix))
            .filter(|p| *p > 0)
            .unwrap_or(m_price);
        let mut diffs: Vec<serde_json::Value> = Vec::new();
        match (p_price, p_stock) {
            (None, _) | (_, None) => {
                diffs.push(serde_json::json!({
                    "field": "수집 없음",
                    "local": "-",
                    "market": "상품수집을 실행하면 비교됩니다"
                }));
            }
            (Some(pp), Some(ps)) => {
                if pp != local_price {
                    diffs.push(serde_json::json!({
                        "field": "판매가", "local": local_price, "market": pp
                    }));
                }
                if ps != m_stock {
                    diffs.push(serde_json::json!({
                        "field": "재고", "local": m_stock, "market": ps
                    }));
                }
                if let Some(st) = &p_status {
                    if st == "판매중지" || st == "품절" {
                        diffs.push(serde_json::json!({
                            "field": "상태", "local": "판매중", "market": st
                        }));
                    }
                }
            }
        }
        out.push(serde_json::json!({
            "account_id": acc_id,
            "market": market,
            "label": label,
            "market_sku": market_sku,
            "diffs": diffs
        }));
    }
    Ok(out)
}

/// 업로드된 마켓 상품의 상태 확인 + 조작용 코드 저장.
/// 쿠팡: 승인 상태 + vendorItemId(승인 후 발급), 네이버: 판매 상태 + originProductNo.
#[tauri::command]
async fn check_market_listing(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
    account_id: i64,
) -> Result<serde_json::Value, String> {
    let (market, creds, market_sku, item_code, origin_no) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let (market_sku, item_code): (String, String) = db
            .query_row(
                "SELECT market_sku, item_code FROM master_uploads WHERE master_id = ?1 AND account_id = ?2 AND uploaded_at != ''",
                params![master_id, account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "이 계정으로 업로드한 이력이 없습니다".to_string())?;
        // 쿠팡 sellerProductId (상세·노출ID 조회 키) — market_sku가 externalVendorSku면 이게 필요
        let origin_no: String = db
            .query_row(
                "SELECT origin_no FROM products WHERE account_id = ?1 AND sku = ?2",
                params![account_id, market_sku],
                |r| r.get(0),
            )
            .unwrap_or_default();
        let creds: HashMap<String, String> = serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds, market_sku, item_code, origin_no)
    };
    // 쿠팡 상태확인 식별자: 조작코드(vi-) > sellerProductId(origin_no) > market_sku.
    // market_sku가 externalVendorSku(숫자 아님)면 sellerProductId를 써야 조회가 된다.
    let coupang_status_id = if !item_code.trim().is_empty() {
        format!("vi-{}", item_code.trim())
    } else if !origin_no.trim().is_empty() {
        origin_no.trim().to_string()
    } else {
        market_sku.clone()
    };
    // 노출ID/상세 조회 키 — sellerProductId 필요 (vi-는 상세가 없으므로 origin_no 우선)
    let coupang_detail_id = if !origin_no.trim().is_empty() {
        origin_no.trim().to_string()
    } else {
        market_sku.clone()
    };
    let status_result = match market.as_str() {
        "쿠팡" => markets::coupang::product_status(&creds, &coupang_status_id).await,
        "스마트스토어" => markets::naver::product_status(&creds, &market_sku).await,
        m => Err(format!("지원하지 않는 마켓: {}", m)),
    };
    let (status, code) = match status_result {
        Ok(result) => result,
        Err(error) => {
            save_market_message(&state, master_id, account_id, "status", &error);
            return Err(error);
        }
    };
    // 쿠팡: 노출상품ID(productId)를 조회해 저장 — 실제 상품 페이지 링크에 사용 (없으면 빈값)
    let display_product_id = if market == "쿠팡" {
        markets::coupang::displayed_product_id(&creds, &coupang_detail_id)
            .await
            .unwrap_or_default()
    } else {
        String::new()
    };
    {
        let db = lock_db(&state)?;
        // 마지막 확인 상태를 저장해 목록(마켓상태 셀)에서 재확인 없이 보이게 한다
        let _ = db.execute(
            "UPDATE master_uploads SET last_status = ?1, last_status_at = datetime('now','localtime')
             WHERE master_id = ?2 AND account_id = ?3",
            params![status, master_id, account_id],
        );
        if let Some(ref c) = code {
            let _ = db.execute(
                "UPDATE master_uploads SET item_code = ?1 WHERE master_id = ?2 AND account_id = ?3",
                params![c, master_id, account_id],
            );
        }
        if !display_product_id.is_empty() {
            let _ = db.execute(
                "UPDATE master_uploads SET display_product_id = ?1 WHERE master_id = ?2 AND account_id = ?3",
                params![display_product_id, master_id, account_id],
            );
        }
    }
    // 옵션 연결고리 저장 + 변경 추적 — 조합 SKU ↔ 마켓 옵션 식별자(네이버 조합 id / 쿠팡 vendorItemId).
    // 저장된 스냅샷과 비교해 옵션 추가/삭제/이름·추가금 변경, 품절↔재개 전환을 감지해 알린다.
    // (재고 수치 자체의 변동은 정상 판매 흐름이라 알리지 않는다 — 소음 방지)
    let option_links = match market.as_str() {
        "쿠팡" => markets::coupang::option_links(&creds, &market_sku).await.unwrap_or_default(),
        "스마트스토어" => markets::naver::option_links(&creds, &market_sku).await.unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut option_diffs: Vec<String> = Vec::new();
    if !option_links.is_empty() {
        let db = lock_db(&state)?;
        let stored: Vec<(String, String, i64, i64)> = {
            let mut stmt = db
                .prepare(
                    "SELECT market_option_id, option_name, price, stock
                     FROM master_option_links WHERE master_id = ?1 AND account_id = ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![master_id, account_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            rows
        };
        // 최초 스냅샷(저장분 없음)은 diff 없이 기록만 한다
        if !stored.is_empty() {
            for (_, opt_id, opt_name, price, stock) in &option_links {
                match stored.iter().find(|(sid, _, _, _)| sid == opt_id) {
                    None => option_diffs.push(format!("옵션 추가됨: {}", opt_name)),
                    Some((_, old_name, old_price, old_stock)) => {
                        if old_name != opt_name && !old_name.is_empty() && !opt_name.is_empty() {
                            option_diffs.push(format!("옵션명 변경: {} → {}", old_name, opt_name));
                        }
                        if *old_price >= 0 && *price >= 0 && old_price != price {
                            option_diffs.push(format!("{} 가격 변경: {}원 → {}원", opt_name, old_price, price));
                        }
                        if *old_stock > 0 && *stock == 0 {
                            option_diffs.push(format!("{} 품절됨", opt_name));
                        } else if *old_stock == 0 && *stock > 0 {
                            option_diffs.push(format!("{} 재고 재개", opt_name));
                        }
                    }
                }
            }
            for (sid, old_name, _, _) in &stored {
                if !option_links.iter().any(|(_, id, _, _, _)| id == sid) {
                    option_diffs.push(format!("옵션 삭제됨: {}", old_name));
                }
            }
        }
        // 스냅샷 교체 — 사라진 링크 정리 후 현재 상태로 upsert
        let _ = db.execute(
            "DELETE FROM master_option_links WHERE master_id = ?1 AND account_id = ?2",
            params![master_id, account_id],
        );
        for (combo_sku, opt_id, opt_name, price, stock) in &option_links {
            let _ = db.execute(
                "INSERT INTO master_option_links
                     (master_id, account_id, combo_sku, option_name, market_option_id, price, stock, last_seen_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now','localtime'))",
                params![master_id, account_id, combo_sku, opt_name, opt_id, price, stock],
            );
        }
    }
    if !option_diffs.is_empty() {
        let diff_message = format!("⚠ 마켓 옵션 변경 감지 — {}", option_diffs.join(" · "));
        save_market_message(&state, master_id, account_id, "option_diff", &diff_message);
        let _ = app.emit(
            "option-diff",
            serde_json::json!({
                "master_id": master_id, "account_id": account_id,
                "market": market, "diffs": option_diffs
            }),
        );
    }
    let message = match &code {
        Some(c) => format!("{} 상태: {} · 조작 코드 {} 저장됨", market, status, c),
        // 로켓그로스 상품은 애초에 조작 코드가 없다 — 승인 대기로 오해하지 않게 별도 안내
        None if status.contains("로켓") => format!(
            "{} 상태: {} · 셀러 앱에서는 삭제·판매중지·가격/재고 변경 불가 (쿠팡 WING에서 처리)",
            market, status
        ),
        None => format!(
            "{} 상태: {} · 조작 코드 미발급 (쿠팡은 승인 완료 후 발급 — 나중에 다시 확인하세요)",
            market, status
        ),
    };
    save_market_message(&state, master_id, account_id, "status", &message);
    Ok(serde_json::json!({
        "market": market,
        "status": status,
        "code": code,
        "display_product_id": display_product_id,
        "option_diffs": option_diffs,
        "message": message
    }))
}

/// 선택한 원본상품들의 마켓 상태를 일괄 확인한다 — 각 상품의 배포 계정 전부(쿠팡·스스)를 대상으로
/// 상태를 읽어 last_status에 저장하고, 상품별 {계정: 상태} 결과를 돌려준다.
/// 실패한 계정은 건너뛰고 나머지를 계속 진행한다 (부분 실패도 결과에 담는다).
#[tauri::command]
async fn check_master_listings(
    state: State<'_, AppState>,
    master_ids: Vec<i64>,
) -> Result<serde_json::Value, String> {
    // 상품별 배포 계정 목록을 먼저 모은다 (마켓·자격증명·SKU까지 한 번에)
    struct Target {
        account_id: i64,
        market: String,
        creds: HashMap<String, String>,
        market_sku: String,
    }
    let mut per_master: Vec<(i64, Vec<Target>)> = Vec::new();
    for &master_id in &master_ids {
        let targets: Vec<Target> = {
            let db = lock_db(&state)?;
            let mut stmt = db
                .prepare(
                    "SELECT u.account_id, a.market, a.credentials, u.market_sku
                     FROM master_uploads u JOIN accounts a ON a.id = u.account_id
                     WHERE u.master_id = ?1 AND u.uploaded_at != ''",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![master_id], |r| {
                    let creds_json: String = r.get(2)?;
                    Ok(Target {
                        account_id: r.get(0)?,
                        market: r.get(1)?,
                        creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                        market_sku: r.get(3)?,
                    })
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            rows
        };
        per_master.push((master_id, targets));
    }

    let mut results: Vec<serde_json::Value> = Vec::new();
    for (master_id, targets) in per_master {
        let mut accounts: Vec<serde_json::Value> = Vec::new();
        for t in targets {
            let outcome = match t.market.as_str() {
                "쿠팡" => markets::coupang::product_status(&t.creds, &t.market_sku).await,
                "스마트스토어" => markets::naver::product_status(&t.creds, &t.market_sku).await,
                m => Err(format!("지원하지 않는 마켓: {}", m)),
            };
            match outcome {
                Ok((status, code)) => {
                    if let Ok(db) = lock_db(&state) {
                        let _ = db.execute(
                            "UPDATE master_uploads SET last_status = ?1, last_status_at = datetime('now','localtime')
                             WHERE master_id = ?2 AND account_id = ?3",
                            params![status, master_id, t.account_id],
                        );
                        if let Some(ref c) = code {
                            let _ = db.execute(
                                "UPDATE master_uploads SET item_code = ?1 WHERE master_id = ?2 AND account_id = ?3",
                                params![c, master_id, t.account_id],
                            );
                        }
                    }
                    let message = match &code {
                        Some(c) => format!("{} 상태: {} · 조작 코드 {} 저장됨", t.market, status, c),
                        None => format!("{} 상태: {}", t.market, status),
                    };
                    save_market_message(&state, master_id, t.account_id, "status", &message);
                    accounts.push(serde_json::json!({
                        "account_id": t.account_id,
                        "market": t.market,
                        "ok": true,
                        "status": status,
                        "code": code,
                    }));
                }
                Err(e) => {
                    save_market_message(&state, master_id, t.account_id, "status", &e);
                    accounts.push(serde_json::json!({
                        "account_id": t.account_id,
                        "market": t.market,
                        "ok": false,
                        "error": e,
                    }));
                }
            }
        }
        results.push(serde_json::json!({
            "master_id": master_id,
            "accounts": accounts,
        }));
    }
    Ok(serde_json::json!({ "results": results }))
}

/// 원본상품과 쿠팡·스스의 실제 재고를 전부 조회하여 원본 대비 차이를 반환한다.
/// master_ids가 비어 있으면 배포된 원본 전체, 값이 있으면 선택한 원본만 조회한다.
#[tauri::command]
async fn compare_live_market_stocks(
    state: State<'_, AppState>,
    master_ids: Vec<i64>,
) -> Result<serde_json::Value, String> {
    struct Target {
        master_id: i64,
        name: String,
        master_stock: i64,
        master_price: i64,
        account_id: i64,
        market: String,
        label: String,
        lookup_sku: String,
        creds: HashMap<String, String>,
    }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT m.id, m.name, m.stock, u.account_id, a.market, a.label,
                        u.market_sku, u.item_code, a.credentials,
                        COALESCE((SELECT p.origin_no FROM products p
                                  WHERE p.account_id=u.account_id AND p.sku=u.market_sku), ''),
                        m.price
                 FROM master_products m
                 JOIN master_uploads u ON u.master_id=m.id
                 JOIN accounts a ON a.id=u.account_id
                 WHERE u.uploaded_at != '' AND a.connected=1 AND a.market IN ('쿠팡','스마트스토어')
                 ORDER BY m.id DESC, CASE a.market WHEN '쿠팡' THEN 1 ELSE 2 END",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| {
            let master_id: i64 = r.get(0)?;
            let market: String = r.get(4)?;
            let market_sku: String = r.get(6)?;
            let item_code: String = r.get(7)?;
            let origin_no: String = r.get(9)?;
            let lookup_sku = if market == "쿠팡" && !item_code.trim().is_empty() {
                format!("vi-{}", item_code.trim())
            } else if market == "쿠팡" && !origin_no.trim().is_empty() {
                format!("sp-{}", origin_no.trim())
            } else if market == "스마트스토어" && !origin_no.trim().is_empty() {
                format!("op-{}", origin_no.trim())
            } else {
                market_sku
            };
            let creds_json: String = r.get(8)?;
            Ok(Target {
                master_id,
                name: r.get(1)?,
                master_stock: r.get(2)?,
                master_price: r.get(10)?,
                account_id: r.get(3)?,
                market,
                label: r.get(5)?,
                lookup_sku,
                creds: serde_json::from_str(&creds_json).unwrap_or_default(),
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
        rows
    };
    let selected: std::collections::HashSet<i64> = master_ids.into_iter().collect();
    let mut rows = Vec::new();
    for t in targets {
        if !selected.is_empty() && !selected.contains(&t.master_id) {
            continue;
        }
        let snapshot = match t.market.as_str() {
            "쿠팡" => markets::coupang::inventory_snapshot(&t.creds, &t.lookup_sku).await,
            "스마트스토어" => markets::naver::inventory_snapshot(&t.creds, &t.lookup_sku).await,
            _ => continue,
        };
        match snapshot {
            Ok(data) => {
                let market_stock = data["stock"].as_i64().unwrap_or(0);
                let market_price = data["price"].as_i64().unwrap_or(0);
                let raw = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());
                save_market_message(&state, t.master_id, t.account_id, "compare", &raw);
                rows.push(serde_json::json!({
                    "master_id": t.master_id, "product": t.name,
                    "master_stock": t.master_stock, "master_price": t.master_price,
                    "account_id": t.account_id,
                    "market": t.market, "label": t.label, "ok": true,
                    "market_stock": market_stock, "market_price": market_price,
                    "difference": market_stock - t.master_stock,
                    "price_difference": market_price - t.master_price,
                    "items": data["items"],
                    "raw": data,
                }));
            }
            Err(error) => {
                save_market_message(&state, t.master_id, t.account_id, "compare", &error);
                rows.push(serde_json::json!({
                    "master_id": t.master_id, "product": t.name,
                    "master_stock": t.master_stock, "master_price": t.master_price,
                    "account_id": t.account_id,
                    "market": t.market, "label": t.label, "ok": false,
                    "error": error,
                }));
            }
        }
    }
    Ok(serde_json::json!({ "rows": rows }))
}

/// 라이브 마켓 가격 가져오기 — 쿠팡·스스 실제 판매가를 조회해 앱 DB에 저장한다.
/// 쿠팡가 → registration.coupang_price, 스스가 → registration.naver_price,
/// 각 계정의 products.price도 실제 판매가로 갱신한다.
/// (원본상품 가격 master_products.price는 바꾸지 않는다 — 원본가는 사용자가 정한다)
#[tauri::command]
async fn sync_live_market_prices(
    state: State<'_, AppState>,
    master_ids: Vec<i64>,
) -> Result<serde_json::Value, String> {
    let snapshot = compare_live_market_stocks(state.clone(), master_ids).await?;
    let rows = snapshot["rows"].as_array().cloned().unwrap_or_default();
    let mut grouped: std::collections::BTreeMap<i64, Vec<serde_json::Value>> =
        std::collections::BTreeMap::new();
    for row in rows {
        if let Some(id) = row["master_id"].as_i64() {
            grouped.entry(id).or_default().push(row);
        }
    }
    let mut results = Vec::new();
    for (master_id, market_rows) in grouped {
        let product = market_rows
            .first()
            .and_then(|r| r["product"].as_str())
            .unwrap_or("")
            .to_string();
        let db = lock_db(&state)?;
        let mut messages = Vec::new();
        let mut coupang_price = 0i64;
        let mut naver_price = 0i64;
        for row in &market_rows {
            let ok = row["ok"].as_bool().unwrap_or(false);
            let market = row["market"].as_str().unwrap_or("");
            let label = row["label"].as_str().unwrap_or("");
            let account_id = row["account_id"].as_i64().unwrap_or(0);
            let market_price = row["market_price"].as_i64().unwrap_or(0);
            if !ok {
                let error = row["error"].as_str().unwrap_or("오류");
                messages.push(format!("{}/{} 조회 실패: {}", market, label, error));
                let _ = save_market_message_in_db(&db, master_id, account_id, "price_sync", error);
                continue;
            }
            if market_price <= 0 {
                let message = format!("{}/{} 가격 0 — 건드리지 않음", market, label);
                messages.push(message.clone());
                let _ = save_market_message_in_db(&db, master_id, account_id, "price_sync", &message);
                continue;
            }
            // 계정 products 테이블의 실제 판매가도 함께 갱신
            let _ = db.execute(
                "UPDATE products SET price=?1 WHERE account_id=?2 AND sku=(SELECT market_sku FROM master_uploads WHERE master_id=?3 AND account_id=?2 AND uploaded_at != '')",
                params![market_price, account_id, master_id],
            );
            if market == "쿠팡" {
                if coupang_price == 0 || market_price < coupang_price {
                    coupang_price = market_price;
                }
            } else if market == "스마트스토어" {
                if naver_price == 0 || market_price < naver_price {
                    naver_price = market_price;
                }
            }
            messages.push(format!("{}/{} {}원", market, label, market_price));
            let raw = serde_json::to_string_pretty(&row["raw"])
                .unwrap_or_else(|_| row["raw"].to_string());
            let _ = save_market_message_in_db(&db, master_id, account_id, "price_sync", &raw);
        }
        // 3가격 저장 — 마켓별 대표가(계정들 중 최소 라이브가)를 registration에 기록
        let registration_raw: String = db
            .query_row(
                "SELECT registration FROM master_products WHERE id=?1",
                params![master_id],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "{}".to_string());
        let mut registration = parse_registration(&registration_raw);
        if coupang_price > 0 {
            registration["coupang_price"] = serde_json::json!(coupang_price.to_string());
        }
        if naver_price > 0 {
            registration["naver_price"] = serde_json::json!(naver_price.to_string());
        }
        let _ = db.execute(
            "UPDATE master_products SET registration=?1 WHERE id=?2",
            params![
                serde_json::to_string(&registration).map_err(|e| e.to_string())?,
                master_id
            ],
        );
        let ok = market_rows.iter().any(|r| r["ok"].as_bool().unwrap_or(false));
        results.push(serde_json::json!({
            "master_id": master_id, "product": product, "ok": ok,
            "coupang_price": coupang_price, "naver_price": naver_price,
            "message": messages.join(" · "),
        }));
    }
    Ok(serde_json::json!({ "results": results }))
}

fn adjusted_market_price(base_price: i64, creds: &HashMap<String, String>) -> i64 {
    let rate = creds
        .get("discount_rate")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|r| *r > 0.0 && *r < 100.0)
        .unwrap_or(0.0);
    let direction = creds.get("price_adjust_direction").map(String::as_str).unwrap_or("minus");
    let factor = if direction == "plus" { 100.0 + rate } else { 100.0 - rate };
    let adjusted = base_price as f64 * factor / 100.0;
    ((adjusted / 10.0).round() as i64 * 10).max(10)
}

#[cfg(test)]
mod price_adjust_tests {
    use super::*;

    #[test]
    fn defaults_to_minus_for_legacy_accounts() {
        let mut creds = HashMap::new();
        creds.insert("discount_rate".into(), "10".into());
        assert_eq!(adjusted_market_price(10_000, &creds), 9_000);
    }

    #[test]
    fn plus_direction_adds_rate() {
        let mut creds = HashMap::new();
        creds.insert("discount_rate".into(), "10".into());
        creds.insert("price_adjust_direction".into(), "plus".into());
        assert_eq!(adjusted_market_price(10_000, &creds), 11_000);
    }

    #[test]
    fn adjustment_rounds_to_ten_won() {
        let mut creds = HashMap::new();
        creds.insert("discount_rate".into(), "7.5".into());
        assert_eq!(adjusted_market_price(9_999, &creds), 9_250);
    }

    /// UT-P0-012 (ACC-005): 잘못된 조정률은 무시하고 원가를 유지하며,
    /// 어떤 입력에서도 음수·0원 판매가나 오버플로가 생기지 않는다.
    #[test]
    fn invalid_rates_keep_base_price_and_result_never_goes_below_ten_won() {
        let with = |rate: &str, direction: Option<&str>| {
            let mut creds = HashMap::new();
            creds.insert("discount_rate".into(), rate.into());
            if let Some(d) = direction {
                creds.insert("price_adjust_direction".into(), d.into());
            }
            creds
        };

        // 0·음수·100 이상·비수치·빈 값 → 조정 없음
        for rate in ["0", "-5", "100", "150", "abc", "", "  "] {
            assert_eq!(
                adjusted_market_price(10_000, &with(rate, None)),
                10_000,
                "조정률 {rate:?}은 무시되어야 한다"
            );
            assert_eq!(
                adjusted_market_price(10_000, &with(rate, Some("plus"))),
                10_000,
                "조정률 {rate:?}은 방향과 무관하게 무시되어야 한다"
            );
        }
        // 설정 자체가 없을 때도 원가 유지
        assert_eq!(adjusted_market_price(10_000, &HashMap::new()), 10_000);

        // 최대 할인율(99.99%)에서도 판매가는 10원 미만으로 내려가지 않는다
        assert_eq!(adjusted_market_price(100, &with("99.99", None)), 10);
        assert_eq!(adjusted_market_price(10, &with("99", None)), 10);
        // 잘못된 원가(0·음수)도 음수 판매가를 만들지 않는다
        assert_eq!(adjusted_market_price(0, &with("10", None)), 10);
        assert_eq!(adjusted_market_price(-5_000, &with("10", None)), 10);

        // 큰 금액에서도 오버플로 없이 10원 단위를 유지한다
        let big = 1_000_000_000_000i64; // 1조원
        let plus = adjusted_market_price(big, &with("50", Some("plus")));
        assert_eq!(plus, 1_500_000_000_000);
        assert_eq!(plus % 10, 0);
        let minus = adjusted_market_price(big, &with("50", None));
        assert_eq!(minus, 500_000_000_000);
        assert!(minus > 0, "감액도 음수로 넘어가지 않는다");
    }
}

/// 기준 재고(master/coupang/naver/min)로 원본과 모든 쿠팡·스스 배포 계정을 맞춘다.
/// 실제 재고 조회가 실패한 상품은 안전상 건너뛴다.
#[tauri::command]
async fn sync_live_market_stocks(
    state: State<'_, AppState>,
    master_ids: Vec<i64>,
    basis: String,
) -> Result<serde_json::Value, String> {
    let snapshot = compare_live_market_stocks(state.clone(), master_ids.clone()).await?;
    let rows = snapshot["rows"].as_array().cloned().unwrap_or_default();
    let mut grouped: std::collections::BTreeMap<i64, Vec<serde_json::Value>> = std::collections::BTreeMap::new();
    for row in rows {
        if let Some(id) = row["master_id"].as_i64() {
            grouped.entry(id).or_default().push(row);
        }
    }
    let mut results = Vec::new();
    for (master_id, market_rows) in grouped {
        let product = market_rows.first().and_then(|r| r["product"].as_str()).unwrap_or("").to_string();
        let master_stock = market_rows.first().and_then(|r| r["master_stock"].as_i64()).unwrap_or(0).max(0);
        if market_rows.iter().any(|r| !r["ok"].as_bool().unwrap_or(false)) {
            for row in &market_rows {
                if !row["ok"].as_bool().unwrap_or(false) {
                    let account_id = row["account_id"].as_i64().unwrap_or(0);
                    let error = row["error"].as_str().unwrap_or("실제 재고 조회 실패");
                    save_market_message(&state, master_id, account_id, "stock_sync", error);
                }
            }
            results.push(serde_json::json!({
                "master_id": master_id, "product": product, "ok": false,
                "message": "실제 재고 조회 실패 계정이 있어 변경하지 않았습니다"
            }));
            continue;
        }
        let coupang: Vec<i64> = market_rows.iter().filter(|r| r["market"] == "쿠팡")
            .filter_map(|r| r["market_stock"].as_i64()).collect();
        let naver: Vec<i64> = market_rows.iter().filter(|r| r["market"] == "스마트스토어")
            .filter_map(|r| r["market_stock"].as_i64()).collect();
        let source = match basis.as_str() {
            "master" => Some(master_stock),
            "coupang" => coupang.iter().min().copied(),
            "naver" => naver.iter().min().copied(),
            "min" => std::iter::once(master_stock).chain(coupang.iter().copied()).chain(naver.iter().copied()).min(),
            _ => return Err(format!("알 수 없는 재고 기준: {}", basis)),
        };
        let Some(target_stock) = source else {
            results.push(serde_json::json!({
                "master_id": master_id, "product": product, "ok": false,
                "message": format!("{} 기준 재고가 없습니다", basis)
            }));
            continue;
        };
        if let Ok(db) = lock_db(&state) {
            let _ = db.execute("UPDATE master_products SET stock=?1 WHERE id=?2", params![target_stock, master_id]);
        }
        let pushed = push_master_to_accounts(
            state.clone(), master_id, None, "stock_sync".into(), Some(target_stock)
        ).await;
        match pushed {
            Ok(accounts) => {
                let failed: Vec<String> = accounts.iter().filter(|r| !r.ok)
                    .map(|r| format!("{}/{}: {}", r.market, r.label, r.message)).collect();
                results.push(serde_json::json!({
                    "master_id": master_id, "product": product, "stock": target_stock,
                    "ok": failed.is_empty(),
                    "message": if failed.is_empty() { "원본·쿠팡·스스 반영 완료".to_string() } else { failed.join(" | ") }
                }));
            }
            Err(e) => results.push(serde_json::json!({
                "master_id": master_id, "product": product, "stock": target_stock,
                "ok": false, "message": e
            })),
        }
    }
    Ok(serde_json::json!({ "results": results }))
}

/// 설정의 계정별 discount_rate로 원본 기준가를 할인 계산해 쿠팡·스스에 각각 반영한다.
#[tauri::command]
async fn apply_account_discount_prices(
    state: State<'_, AppState>,
    master_ids: Vec<i64>,
) -> Result<serde_json::Value, String> {
    struct Target { master_id: i64, product: String, base_price: i64, account_id: i64, market: String, label: String, creds: HashMap<String, String> }
    let targets: Vec<Target> = {
        let db = lock_db(&state)?;
        let mut stmt = db.prepare(
            "SELECT m.id,m.name,m.price,u.account_id,a.market,a.label,a.credentials
             FROM master_products m JOIN master_uploads u ON u.master_id=m.id
             JOIN accounts a ON a.id=u.account_id
             WHERE u.uploaded_at != '' AND a.connected=1 AND a.market IN ('쿠팡','스마트스토어')"
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| {
            let raw: String = r.get(6)?;
            Ok(Target { master_id:r.get(0)?, product:r.get(1)?, base_price:r.get(2)?, account_id:r.get(3)?, market:r.get(4)?, label:r.get(5)?, creds:serde_json::from_str(&raw).unwrap_or_default() })
        }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>,_>>().map_err(|e| e.to_string())?;
        rows
    };
    let selected: std::collections::HashSet<i64> = master_ids.into_iter().collect();
    let mut results = Vec::new();
    for t in targets {
        if !selected.is_empty() && !selected.contains(&t.master_id) { continue; }
        let rate = t.creds.get("discount_rate").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
        let direction = t.creds.get("price_adjust_direction").map(String::as_str).unwrap_or("minus");
        let price = adjusted_market_price(t.base_price, &t.creds);
        let pushed = push_master_to_accounts(state.clone(), t.master_id, Some(t.account_id), "price".into(), Some(price)).await;
        match pushed {
            Ok(rows) => {
                let ok = rows.iter().all(|r| r.ok);
                let message = rows.first().map(|r| r.message.clone()).unwrap_or_default();
                results.push(serde_json::json!({"master_id":t.master_id,"product":t.product,"market":t.market,"label":t.label,"rate":rate,"direction":direction,"price":price,"ok":ok,"message":message}));
            }
            Err(e) => results.push(serde_json::json!({"master_id":t.master_id,"product":t.product,"market":t.market,"label":t.label,"rate":rate,"direction":direction,"price":price,"ok":false,"message":e})),
        }
    }
    Ok(serde_json::json!({ "results": results }))
}

/// 원본 상품을 대상 마켓 계정에 등록(업로드). 성공 시 master_uploads에 이력 기록 +
/// 기존 register 흐름과 동일하게 대상 계정 products에도 복사한다.
#[tauri::command]
async fn register_master_to_market(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
    target_account_id: i64,
) -> Result<String, String> {
    let (mut listing, market, mut creds, registration) = {
        let db = lock_db(&state)?;
        let (listing0, registration, options_raw) = db
            .query_row(
                "SELECT name, sku, price, stock, image_url, detail_html, options, registration
                 FROM master_products WHERE id = ?1",
                params![master_id],
                |r| {
                    let options_raw: String = r.get(6)?;
                    let registration_raw: String = r.get(7)?;
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        options_raw,
                        registration_raw,
                    ))
                },
            )
            .map(|(name, sku, price, stock, image_url, detail_html, options_raw, registration_raw)| {
                let registration = parse_registration(&registration_raw);
                let listing = markets::NewListing {
                    name, sku, price, stock, image_url, detail_html,
                    brand: registration_string(&registration, "brand"),
                    manufacturer: registration_string(&registration, "manufacturer"),
                    keywords: registration_list(&registration, "keywords", 20),
                    additional_images: registration_list(&registration, "additional_images", 9),
                    option_groups: vec![],
                    option_combos: vec![],
                    sale_price: 0,
                };
                (listing, registration, options_raw)
            })
            .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![target_account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "대상 계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        let mut listing = listing0;
        let options_v = parse_options(&options_raw);
        listing.option_groups = options_to_listing(&options_v, &market);
        listing.option_combos = options_to_combos(&options_v, &market);
        (listing, market, creds, registration)
    };

    // 재고 0은 업로드 불가 — 프론트 가드가 뚫려도 서버에서 한 번 더 막는다.
    if listing.stock == 0 {
        return Err("재고 0 — 업로드 불가입니다. 재고를 입력한 뒤 배포하세요".into());
    }

    // 진행 단계 이벤트 — 오른쪽 검증 패널이 실시간으로 표시한다
    let emit_step = |step: &str, n: i64| {
        let _ = app.emit(
            "upload-progress",
            serde_json::json!({
                "masterId": master_id, "accountId": target_account_id,
                "market": market, "step": step, "n": n, "total": 4
            }),
        );
    };
    emit_step("상품 데이터 준비 완료", 1);
    // 검색 키워드: 마켓별 입력(naver_keywords/coupang_keywords) 우선, 없으면 공통(keywords)
    // 네이버는 태그 공백 제거·제한 태그 필터를 등록(naver.rs) 단계에서 자동 적용한다
    let market_kw = registration_list(
        &registration,
        if market == "쿠팡" { "coupang_keywords" } else { "naver_keywords" },
        20,
    );
    if !market_kw.is_empty() {
        listing.keywords = market_kw;
    }
    emit_step("이미지 발행 · 상세페이지 조립 중", 2);
    // 로컬 이미지가 있으면 공개 URL로 변환해 대표/추가 이미지에 반영 (캐시 사용)
    if let Err(error) = ensure_master_image_urls(&app, &state, master_id, target_account_id, &mut listing).await {
        save_market_message(&state, master_id, target_account_id, "register", &error);
        return Err(error);
    }
    apply_registration_profile(&mut listing, &market, &mut creds, &registration);
    emit_step("마켓 등록 API 호출 중", 3);
    let registered = match markets::register_product(&market, &creds, &listing).await {
        Ok(registered) => registered,
        Err(error) => {
            save_market_message(&state, master_id, target_account_id, "register", &error);
            return Err(error);
        }
    };
    emit_step("등록 완료 — 이력 기록", 4);

    let market_sku = registered
        .market_product_no
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| listing.sku.clone());
    {
        let opts_json = listing_options_json(&listing)?;
        let db = lock_db(&state)?;
        db.execute(
            "INSERT INTO products
                 (account_id, name, sku, price, stock, status, image_url, detail_html, options, registration)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(account_id, sku) DO UPDATE SET
                 name = excluded.name, price = excluded.price, stock = excluded.stock,
                 status = excluded.status, image_url = excluded.image_url,
                 detail_html = excluded.detail_html, options = excluded.options,
                 registration = excluded.registration",
            params![
                target_account_id,
                listing.name,
                market_sku,
                listing.price,
                listing.stock,
                stock_status(listing.stock),
                listing.image_url,
                listing.detail_html,
                opts_json,
                serde_json::to_string(&registration).map_err(|e| e.to_string())?
            ],
        )
        .map_err(|e| e.to_string())?;
        save_upload_success_in_db(
            &db,
            master_id,
            target_account_id,
            &market_sku,
            &registered.message,
        )?;
    }
    Ok(registered.message)
}

/* ───────────────────────── 앱 설정 (이미지 폴더 / DB 경로) ───────────────────────── */

#[derive(Serialize, serde::Deserialize, Clone, Default)]
struct AppSettings {
    /// 이미지 보관함 폴더 (비우면 앱 데이터 폴더의 images/)
    #[serde(default)]
    image_dir: String,
    /// DB 파일 경로 (비우면 앱 데이터 폴더의 smartku.db) — 변경은 앱 재시작 후 적용
    #[serde(default)]
    db_path: String,
    /// Cloudflare R2 — 이미지 공개 호스팅·DB 백업 (사용자가 설정에서 직접 등록)
    #[serde(default)]
    cloudflare: cloudflare::R2Config,
    /// 기존 로컬 데이터(보관함 이미지·상세이미지·DB) 서버 이전 완료 여부
    #[serde(default)]
    migrated_to_remote: bool,
    /// Codex AI 모델 (기본값 gpt-5.6-luna — 가장 저렴 $1/$6. 상위: terra·5.5)
    #[serde(default = "default_ai_model")]
    ai_model: String,
    /// Codex 리즈닝 에포트 (기본값 minimal — 가장 저렴·빠름. minimal/low/medium/high)
    #[serde(default = "default_ai_effort")]
    ai_effort: String,
    /// Chrome 상품 수집 확장과 최초 1회 페어링하는 영구 토큰
    #[serde(default)]
    browser_bridge_token: String,
    /// 도매매(도매꾹 supply) OpenAPI 키 — 위탁 상품 수집용
    #[serde(default)]
    domeme_api_key: String,
    /// 배송비 프리셋 — 편집 화면 입력칸 아래 태그로 표시 (키: delivery_charge 등, 값: 금액 목록)
    #[serde(default)]
    fee_presets: HashMap<String, Vec<i64>>,
    /// 텍스트 프리셋 — 브랜드·제조사 등 (키: brand/manufacturer, 값: 문자열 목록)
    #[serde(default)]
    text_presets: HashMap<String, Vec<String>>,
}

fn settings_file(app: &tauri::AppHandle) -> std::path::PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("settings.json")
}

fn store_settings(app: &tauri::AppHandle, s: &AppSettings) -> Result<(), String> {
    let file = settings_file(app);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&file, serde_json::to_string_pretty(s).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn load_settings(app: &tauri::AppHandle) -> AppSettings {
    std::fs::read_to_string(settings_file(app))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        // 설정 파일이 없을 때도 serde 필드 기본값(ai_effort=minimal 등)이 적용되도록 빈 JSON을 파싱한다.
        .unwrap_or_else(|| serde_json::from_str("{}").unwrap_or_default())
}

/// 실제 사용할 이미지 폴더 경로 (설정값 우선, 없으면 기본, 폴더 자동 생성)
fn image_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    let s = load_settings(app);
    let dir = if s.image_dir.trim().is_empty() {
        app.path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("images")
    } else {
        std::path::PathBuf::from(s.image_dir.trim())
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("이미지 폴더 생성 실패: {}", e))?;
    Ok(dir)
}


#[tauri::command]
fn system_status(
    app: tauri::AppHandle,
    state: State<AppState>,
    bridge: State<'_, browser_bridge::BrowserBridge>,
) -> Result<serde_json::Value, String> {
    let settings = load_settings(&app);
    let data_dir = app.path().app_data_dir().map(|p| p.display().to_string()).unwrap_or_default();

    // 실제 사용 중인 DB 파일 경로 (설정 우선, 없으면 앱 데이터 폴더)
    let db_file = if settings.db_path.trim().is_empty() {
        std::path::PathBuf::from(&data_dir).join("smartku.db")
    } else {
        std::path::PathBuf::from(settings.db_path.trim())
    };
    let file_size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let db_size = file_size(&db_file);

    // 테이블별 행 수 (개인 DB 주요 테이블)
    let mut tables = Vec::new();
    if let Ok(db) = lock_db(&state) {
        for t in [
            "businesses", "accounts", "products", "master_products", "master_uploads",
            "orders", "settlements", "master_option_links", "image_urls",
        ] {
            let n: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {}", t), [], |r| r.get(0))
                .unwrap_or(-1);
            tables.push(serde_json::json!({ "name": t, "rows": n }));
        }
    }

    // 이미지 보관함 현황
    let img_dir = image_dir(&app)?;
    let (mut img_count, mut img_bytes) = (0i64, 0u64);
    if let Ok(read) = std::fs::read_dir(&img_dir) {
        for e in read.flatten() {
            if e.path().is_file() {
                img_count += 1;
                img_bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }

    // 백업 목록 (backups/)
    let mut backups = Vec::new();
    if let Some(parent) = db_file.parent() {
        if let Ok(read) = std::fs::read_dir(parent.join("backups")) {
            let mut entries: Vec<_> = read
                .flatten()
                .filter(|e| e.path().extension().map_or(false, |x| x == "db"))
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries.iter().rev().take(10) {
                backups.push(serde_json::json!({
                    "name": e.file_name().to_string_lossy(),
                    "size": e.metadata().map(|m| m.len()).unwrap_or(0),
                }));
            }
        }
    }

    // 구동 필수/권장 설정 체크리스트
    let bridge_connected = bridge.connected();
    let checklist = serde_json::json!([
        {
            "key": "accounts",
            "label": "마켓 계정 연동 (스마트스토어·쿠팡)",
            "ok": tables.iter().find(|t| t["name"] == "accounts").and_then(|t| t["rows"].as_i64()).unwrap_or(0) > 0,
            "detail": "상품 업로드·주문 수집에 필요합니다",
            "page": "markets"
        },
        {
            "key": "ai",
            "label": "AI (Codex CLI) 설치",
            "ok": ai::codex_installed(),
            "detail": "상품명·상세페이지·옵션 AI 상품화에 필요 — 없으면 첫 사용 시 자동 설치 시도",
            "page": "settings"
        },
        {
            "key": "cloudflare",
            "label": "Cloudflare R2 서버 저장 (권장)",
            "ok": settings.cloudflare.ready(),
            "detail": "DB·이미지를 서버(R2)에 저장해 여러 기기에서 공유하고 안전하게 백업합니다 — 로컬 전용보다 강력히 권장",
            "page": "settings"
        },
        {
            "key": "domeme",
            "label": "도매매 OpenAPI 키 (위탁 수집)",
            "ok": !settings.domeme_api_key.trim().is_empty(),
            "detail": "도매매 상품 검색·가져오기에 필요 (위탁 소싱 시)",
            "page": "settings"
        },
        {
            "key": "bridge",
            "label": "Chrome 수집 확장 연결",
            "ok": bridge_connected > 0,
            "detail": "아마존 웹 수집에 필요 (구매대행 소싱 시)",
            "page": "settings"
        }
    ]);

    Ok(serde_json::json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "schema_revision": db::SCHEMA_REVISION,
        "db": {
            "path": db_file.display().to_string(),
            "size": db_size,
            "tables": tables,
            "remote_db": settings.cloudflare.remote_db,
        },
        "images": {
            "dir": img_dir.display().to_string(),
            "count": img_count,
            "size": img_bytes,
        },
        "backups": backups,
        "checklist": checklist,
    }))
}

/// 설정 CLI 디스패처 — 앱의 모든 설정값을 명령 하나로 조회·변경한다.
/// Codex(및 도우미 채팅)가 자연어를 이 명령으로 변환해 앱 설정을 전부 컨트롤한다.
/// 자격증명·비밀번호 같은 민감값은 여기서 다루지 않는다(마켓연동 화면에서 직접 입력).
/// 명령 목록:
///   list                                  — 현재 설정 전체(JSON)
///   set-margin <유형> <퍼센트>            — 유형별 마진% (사입·위탁·리셀·구매대행)
///   set-fee <키> <숫자,목록>              — 배송비 프리셋 (delivery_charge·return_charge 등)
///   set-domeme-key <키>                    — 도매매 OpenAPI 키
///   set-ai <모델> [에포트]                 — Codex 모델·리즈닝 에포트
#[cfg(test)]
mod assistant_batch_tests {
    use super::*;

    fn batch_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db::init_schema(&db).unwrap();
        for (name, sku, price, stock) in [
            ("여름 반팔티 블랙", "TEE-1", 12_000, 10),
            ("여름 반팔티 화이트", "TEE-2", 12_000, 4),
            ("겨울 패딩", "PAD-1", 90_000, 2),
        ] {
            db.execute(
                "INSERT INTO master_products (name, sku, price, stock, registration)
                 VALUES (?1, ?2, ?3, ?4, '{}')",
                params![name, sku, price, stock],
            )
            .unwrap();
        }
        db
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// 미리보기/적용 게이트를 app_command와 동일한 규칙으로 재현한다.
    /// (app_command 본체는 AppHandle이 필요해 커맨드 밖에서 호출할 수 없다)
    fn run_batch(
        db: &Connection,
        command: &str,
        raw_args: &[&str],
    ) -> Result<serde_json::Value, String> {
        let args = args(raw_args);
        let q = args.first().cloned().unwrap_or_default();
        let apply = args.last().map(|s| s == "apply").unwrap_or(false);
        let like = format!("%{}%", q);
        let where_sql = if q.is_empty() {
            "1=1"
        } else {
            "(name LIKE ?1 OR sku LIKE ?1)"
        };
        let count: i64 = if q.is_empty() {
            db.query_row("SELECT COUNT(*) FROM master_products", [], |r| r.get(0))
                .unwrap_or(0)
        } else {
            db.query_row(
                &format!("SELECT COUNT(*) FROM master_products WHERE {}", where_sql),
                params![like],
                |r| r.get(0),
            )
            .unwrap_or(0)
        };
        if count == 0 {
            return Ok(serde_json::json!({ "count": 0, "applied": false }));
        }
        if q.is_empty() && apply {
            return Err("전체 상품 일괄 변경은 위험합니다 — 검색어로 대상을 좁혀 주세요".into());
        }
        let set_sql = batch_set_sql(command, &args)?;
        if !apply {
            return Ok(serde_json::json!({ "count": count, "preview": true }));
        }
        let update_sql = format!("UPDATE master_products SET {} WHERE {}", set_sql, where_sql);
        let changed = if q.is_empty() {
            db.execute(&update_sql, []).map_err(|e| e.to_string())?
        } else {
            db.execute(&update_sql, params![like])
                .map_err(|e| e.to_string())?
        };
        Ok(serde_json::json!({ "count": changed, "applied": true }))
    }

    fn price_of(db: &Connection, sku: &str) -> i64 {
        db.query_row(
            "SELECT price FROM master_products WHERE sku=?1",
            params![sku],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn name_of(db: &Connection, sku: &str) -> String {
        db.query_row(
            "SELECT name FROM master_products WHERE sku=?1",
            params![sku],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// UT-P0-017 (AST-003): 미리보기는 DB를 바꾸지 않고 대상 건수만 알려주며,
    /// apply가 붙은 호출만 실제로 UPDATE를 실행한다.
    #[test]
    fn preview_never_changes_data_and_only_apply_updates() {
        let db = batch_db();

        // 미리보기 — 건수는 맞지만 값은 그대로
        let preview = run_batch(&db, "set-price", &["반팔티", "=9900"]).unwrap();
        assert_eq!(preview["count"], 2);
        assert_eq!(preview["preview"], true);
        assert_eq!(price_of(&db, "TEE-1"), 12_000);
        assert_eq!(price_of(&db, "TEE-2"), 12_000);

        // 적용 — 대상만 바뀐다
        let applied = run_batch(&db, "set-price", &["반팔티", "=9900", "apply"]).unwrap();
        assert_eq!(applied["count"], 2);
        assert_eq!(applied["applied"], true);
        assert_eq!(price_of(&db, "TEE-1"), 9_900);
        assert_eq!(price_of(&db, "TEE-2"), 9_900);
        assert_eq!(price_of(&db, "PAD-1"), 90_000, "대상 밖 상품은 불변");

        // 조건에 맞는 상품이 없으면 0건으로 끝난다
        let none = run_batch(&db, "set-price", &["존재하지않는상품", "=100", "apply"]).unwrap();
        assert_eq!(none["count"], 0);
    }

    /// UT-P0-017 (AST-003): 검색어 없는 apply는 실행하지 않고 명시 오류를 낸다.
    #[test]
    fn apply_without_a_search_term_is_refused() {
        let db = batch_db();
        let err = run_batch(&db, "set-price", &["", "=1000", "apply"]).unwrap_err();
        assert!(err.contains("검색어로 대상을 좁혀"), "{err}");
        assert_eq!(price_of(&db, "TEE-1"), 12_000);
        assert_eq!(price_of(&db, "PAD-1"), 90_000);

        // 검색어 없는 미리보기는 허용된다 (전체 건수 확인 용도)
        let preview = run_batch(&db, "set-price", &["", "=1000"]).unwrap();
        assert_eq!(preview["count"], 3);
        assert_eq!(price_of(&db, "TEE-1"), 12_000);
    }

    /// UT-P0-017 (AST-003): 잘못된 인자는 SQL을 만들기 전에 명시 오류로 막는다.
    #[test]
    fn invalid_batch_arguments_are_rejected_before_any_update() {
        let db = batch_db();
        let cases: Vec<(&str, Vec<&str>, &str)> = vec![
            ("set-price", vec!["반팔티", "만원", "apply"], "형식으로 입력"),
            ("set-price", vec!["반팔티", "*0", "apply"], "0보다 커야"),
            ("set-stock", vec!["반팔티", "많이", "apply"], "숫자여야"),
            ("rename", vec!["반팔티", "", "새이름", "apply"], "찾을 말"),
            ("append-name", vec!["반팔티", "middle", "문구", "apply"], "prefix 또는 suffix"),
            ("append-name", vec!["반팔티", "prefix", "  ", "apply"], "붙일 문구"),
            ("add-keyword", vec!["반팔티", "11번가", "키워드", "apply"], "naver 또는 coupang"),
            ("add-keyword", vec!["반팔티", "naver", "", "apply"], "키워드를 입력"),
            ("set-category", vec!["반팔티", "naver", "", "apply"], "카테고리 코드"),
            ("set-category", vec!["반팔티", "지마켓", "123", "apply"], "naver·coupang·both"),
            ("set-market-name", vec!["반팔티", "naver", " ", "apply"], "상품명을 입력"),
            ("set-margin-price", vec!["반팔티", "-10", "apply"], "0 이상"),
            ("add-label", vec!["반팔티", "", "apply"], "라벨을 입력"),
            ("set-origin", vec!["반팔티", "", "apply"], "원산지코드"),
            ("set-outbound", vec!["반팔티", "이틀", "apply"], "숫자여야"),
        ];
        for (command, raw, needle) in cases {
            let err = run_batch(&db, command, &raw).unwrap_err();
            assert!(err.contains(needle), "{command} {raw:?} → {err}");
        }
        // 어떤 실패도 데이터를 바꾸지 않았다
        assert_eq!(price_of(&db, "TEE-1"), 12_000);
        assert_eq!(name_of(&db, "TEE-1"), "여름 반팔티 블랙");
    }

    /// UT-P0-018 (AST-001, AST-005, AST-007): 화이트리스트 밖 액션 키와
    /// 정의되지 않은 batch 명령은 실행되지 않고, 어떤 조합으로도 마켓 신규 등록이 일어나지 않는다.
    #[test]
    fn only_whitelisted_actions_and_commands_are_dispatched() {
        // 허용 액션 4개
        assert_eq!(setup_action("cmd"), SetupAction::Cmd);
        assert_eq!(setup_action("install_codex"), SetupAction::InstallCodex);
        assert_eq!(setup_action("codex_login"), SetupAction::CodexLogin);
        assert_eq!(setup_action("install_wrangler"), SetupAction::InstallWrangler);

        // 그 외 — 마켓 등록·삭제성 액션은 어떤 이름으로도 통과하지 않는다
        for key in [
            "",
            "CMD",
            " cmd",
            "register_product",
            "register",
            "upload_all",
            "publish",
            "push_master",
            "delete_product",
            "stop_selling",
            "restore_db_backup",
            "../cmd",
        ] {
            assert_eq!(
                setup_action(key),
                SetupAction::Unsupported,
                "{key:?}는 도우미가 실행하면 안 된다"
            );
        }

        // batch 명령도 화이트리스트다 — 정의되지 않은 명령은 SQL을 만들지 않는다
        for command in [
            "register",
            "upload",
            "publish",
            "delete",
            "drop",
            "set-price;DROP TABLE master_products",
            "",
            "SET-PRICE",
        ] {
            let err = batch_set_sql(command, &args(&["반팔티", "=1000"])).unwrap_err();
            assert!(
                err.contains("지원하지 않는 일괄 명령"),
                "{command:?} → {err}"
            );
        }

        // 정의된 명령은 모두 UPDATE의 SET 절만 만든다 (마켓 API 호출·등록 구문 없음)
        let defined: Vec<(&str, Vec<&str>)> = vec![
            ("rename", vec!["반팔티", "여름", "봄"]),
            ("set-price", vec!["반팔티", "=9900"]),
            ("set-sale-price", vec!["반팔티", "-1000"]),
            ("set-stock", vec!["반팔티", "7"]),
            ("append-name", vec!["반팔티", "suffix", "특가"]),
            ("set-margin-price", vec!["반팔티", "30"]),
            ("set-stage", vec!["반팔티", "검수대기"]),
            ("set-favorite", vec!["반팔티", "on"]),
            ("set-memo", vec!["반팔티", "메모"]),
            ("add-label", vec!["반팔티", "여름상품"]),
            ("set-origin", vec!["반팔티", "0200037"]),
            ("set-outbound", vec!["반팔티", "3"]),
            ("add-keyword", vec!["반팔티", "naver", "여름옷"]),
            ("set-category", vec!["반팔티", "both", "50000000"]),
            ("set-market-name", vec!["반팔티", "coupang", "쿠팡 이름"]),
        ];
        for (command, raw) in defined {
            let sql = batch_set_sql(command, &args(&raw))
                .unwrap_or_else(|e| panic!("{command} 실패: {e}"));
            let lowered = sql.to_ascii_lowercase();
            // SET 절은 UPDATE의 일부다 — 다른 문장을 이어붙이거나 외부로 나가지 않는다
            assert!(!sql.contains(';'), "{command}: SET 절에 문장 구분자가 있다: {sql}");
            for forbidden in [
                "insert into",
                "delete from",
                "drop table",
                "attach ",
                "http://",
                "https://",
                "master_uploads",
                "accounts",
            ] {
                assert!(
                    !lowered.contains(forbidden),
                    "{command}의 SET 절에 {forbidden}가 있으면 안 된다: {sql}"
                );
            }
        }
    }

    /// UT-P0-017 (AST-003): apply가 실제로 옳은 값을 쓰는지 — 대표 명령별 결과 확인.
    #[test]
    fn applied_batch_commands_write_the_expected_values() {
        let db = batch_db();

        run_batch(&db, "rename", &["반팔티", "여름 ", "", "apply"]).unwrap();
        assert_eq!(name_of(&db, "TEE-1"), "반팔티 블랙");

        run_batch(&db, "set-price", &["반팔티", "+1000", "apply"]).unwrap();
        assert_eq!(price_of(&db, "TEE-1"), 13_000);
        run_batch(&db, "set-price", &["반팔티", "*1.1", "apply"]).unwrap();
        assert_eq!(price_of(&db, "TEE-1"), 14_300, "100원 단위 반올림");
        run_batch(&db, "set-price", &["반팔티", "-99999", "apply"]).unwrap();
        assert_eq!(price_of(&db, "TEE-1"), 0, "감액은 0 아래로 내려가지 않는다");

        run_batch(&db, "set-stock", &["반팔티", "-5", "apply"]).unwrap();
        let stock: i64 = db
            .query_row(
                "SELECT stock FROM master_products WHERE sku='TEE-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stock, 0, "음수 재고는 0으로 보정");

        // 키워드는 중복 없이 누적된다
        run_batch(&db, "add-keyword", &["TEE-1", "naver", "여름옷", "apply"]).unwrap();
        run_batch(&db, "add-keyword", &["TEE-1", "naver", "여름옷", "apply"]).unwrap();
        run_batch(&db, "add-keyword", &["TEE-1", "naver", "반팔", "apply"]).unwrap();
        let keywords: String = db
            .query_row(
                "SELECT json_extract(registration, '$.naver_keywords') FROM master_products WHERE sku='TEE-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(keywords, "여름옷, 반팔");

        // 라벨도 중복 없이 누적
        run_batch(&db, "add-label", &["TEE-1", "여름상품", "apply"]).unwrap();
        run_batch(&db, "add-label", &["TEE-1", "여름상품", "apply"]).unwrap();
        let labels: String = db
            .query_row(
                "SELECT labels FROM master_products WHERE sku='TEE-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&labels).unwrap(),
            vec!["여름상품".to_string()]
        );
    }
}

/// 하루 한 개인 일일 백업 키 (SYNC-008) — 날짜만으로 결정되므로 같은 날은 항상 같은 키다.
fn daily_backup_key(day: chrono::NaiveDate) -> String {
    format!(
        "{}/sku-daily-{}.db",
        cloudflare::KEY_DB_BACKUPS,
        day.format("%Y%m%d")
    )
}

/// 정리 대상 백업 키 (SYNC-008) — 최근 7일은 남기고 8~15일 전 구간만 지운다.
/// 앱을 며칠 켜지 않아 밀린 백업도 하루 한 번씩 따라잡아 정리된다.
fn expired_backup_keys(today: chrono::NaiveDate) -> Vec<String> {
    (8..=15i64)
        .filter_map(|days_ago| today.checked_sub_days(chrono::Days::new(days_ago as u64)))
        .map(daily_backup_key)
        .collect()
}

/// 옵션 일괄 조작 적용 (AST-004) — 옵션 JSON만 다루는 순수 함수.
/// 반환: (변경된 옵션 JSON, 매칭 건수). 매칭이 0이면 원본과 같은 값을 돌려준다.
/// rename은 수집처 연결(source_value·source_values)을 최초 1회만 백필해 재수집 매칭을 유지한다.
fn apply_option_batch(
    command: &str,
    options_raw: &str,
    opt_val: &str,
    new_val: &str,
    num: i64,
) -> (serde_json::Value, usize) {
    let mut v = parse_options(options_raw);
    let mut hits = 0usize;
    for mk in ["naver", "coupang"] {
        if let Some(gs) = v[mk]["groups"].as_array_mut() {
            for g in gs.iter_mut() {
                if let Some(items) = g["items"].as_array_mut() {
                    for it in items.iter_mut() {
                        if it["value"].as_str() == Some(opt_val) {
                            if command == "rename-option" {
                                // 수집처 연결고리 보존 — 원본값이 비어 있을 때만 채운다
                                if it["source_value"].as_str().map_or(true, |s| s.is_empty()) {
                                    it["source_value"] = serde_json::json!(opt_val);
                                }
                                it["value"] = serde_json::json!(new_val);
                            }
                            hits += 1;
                        }
                    }
                }
            }
        }
        if let Some(combos) = v[mk]["combos"].as_array_mut() {
            for c in combos.iter_mut() {
                let has = c["values"]
                    .as_array()
                    .map_or(false, |vals| vals.iter().any(|x| x.as_str() == Some(opt_val)));
                if !has {
                    continue;
                }
                hits += 1;
                match command {
                    "rename-option" => {
                        let old_vals = c["values"].clone();
                        if let Some(vals) = c["values"].as_array_mut() {
                            for x in vals.iter_mut() {
                                if x.as_str() == Some(opt_val) {
                                    *x = serde_json::json!(new_val);
                                }
                            }
                        }
                        if c["source_values"].as_array().map_or(true, |a| a.is_empty()) {
                            c["source_values"] = old_vals;
                        }
                    }
                    "set-option-stock" => {
                        c["stock"] = serde_json::json!(num.max(0));
                    }
                    "set-option-price" => {
                        c["price"] = serde_json::json!(num);
                    }
                    _ => {}
                }
            }
        }
    }
    (v, hits)
}

/// AI 비서 일괄 조작(batch)의 SET 절 구성 (AST-003).
/// DB·네트워크 없이 명령과 인자만으로 결정되며, 지원하지 않는 형식은 명시 오류를 돌려준다.
fn batch_set_sql(command: &str, args: &[String]) -> Result<String, String> {
    let arg = |i: usize| args.get(i).map(|v| v.trim().to_string()).unwrap_or_default();
    let sql: String = match command {
            "rename" => {
                // 치환 문구는 공백까지 정확히 매칭해야 하므로 raw(비trim) 인자 사용
                let old = args.get(1).cloned().unwrap_or_default();
                let new = args.get(2).cloned().unwrap_or_default();
                if old.is_empty() { return Err("바꿀 대상 문구(찾을 말)를 지정하세요".into()); }
                format!("name = TRIM(REPLACE(name, '{}', '{}'))", old.replace('\'', "''"), new.replace('\'', "''"))
            }
            "set-stock" => {
                let n: i64 = arg(1).parse().map_err(|_| "수량은 숫자여야 합니다".to_string())?;
                format!("stock = {}", n.max(0))
            }
            "append-name" => {
                // append-name <검색어> <prefix|suffix> <문구> — 문구는 raw 사용
                let pos = arg(1);
                let text = args.get(2).cloned().unwrap_or_default().replace('\'', "''");
                if text.trim().is_empty() { return Err("붙일 문구를 입력하세요".into()); }
                match pos.as_str() {
                    "prefix" => format!("name = '{} ' || name", text),
                    "suffix" => format!("name = name || ' {}'", text),
                    _ => return Err("위치는 prefix 또는 suffix 여야 합니다".into()),
                }
            }
            "set-margin-price" => {
                // set-margin-price <검색어> <마진%> — 원가(registration.cost_price)×(1+마진%), 100원 올림
                let m: f64 = arg(1).parse().map_err(|_| "마진%는 숫자여야 합니다".to_string())?;
                if m < 0.0 { return Err("마진%는 0 이상이어야 합니다".into()); }
                // 원가가 있는 상품만 (cost_price>0)
                format!(
                    "price = CASE WHEN CAST(COALESCE(json_extract(registration,'$.cost_price'),0) AS INTEGER) > 0
                                  THEN CAST((CEIL(CAST(json_extract(registration,'$.cost_price') AS REAL) * {mult} / 100.0)) * 100 AS INTEGER)
                                  ELSE price END",
                    mult = 1.0 + m / 100.0
                )
            }
            "set-price" | "set-sale-price" => {
                let op = arg(1);
                let col = "price"; // 미리보기·판매가 기준. sale는 registration에 별도 반영
                let expr = if let Some(v) = op.strip_prefix('=') {
                    let n: i64 = v.trim().parse().map_err(|_| "가격은 숫자여야 합니다".to_string())?;
                    format!("{}", n.max(0))
                } else if let Some(v) = op.strip_prefix('+') {
                    let n: i64 = v.trim().parse().map_err(|_| "증가액은 숫자여야 합니다".to_string())?;
                    format!("{} + {}", col, n)
                } else if let Some(v) = op.strip_prefix('-') {
                    let n: i64 = v.trim().parse().map_err(|_| "감소액은 숫자여야 합니다".to_string())?;
                    format!("MAX(0, {} - {})", col, n)
                } else if let Some(v) = op.strip_prefix('*') {
                    let f: f64 = v.trim().parse().map_err(|_| "배율은 숫자여야 합니다".to_string())?;
                    if f <= 0.0 { return Err("배율은 0보다 커야 합니다".into()); }
                    // 100원 단위 반올림
                    format!("CAST(ROUND({} * {} / 100.0) * 100 AS INTEGER)", col, f)
                } else {
                    return Err("연산은 =10000 · +1000 · -500 · *1.1 형식으로 입력하세요".into());
                };
                if command == "set-sale-price" {
                    // 할인가는 registration의 마켓별 sale_price에 반영
                    format!(
                        "registration = json_set(registration, '$.naver_sale_price', {expr}, '$.coupang_sale_price', {expr})",
                        expr = expr
                    )
                } else {
                    format!("price = {}", expr)
                }
            }
            // ── 정리 메타 ──
            "set-stage" => {
                // set-stage <검색어> <단계>  (수집됨/정리중/검수대기/촬영대기/등록완료/보류/재확인 등 자유값)
                let v = args.get(1).cloned().unwrap_or_default();
                format!("stage = '{}'", v.trim().replace('\'', "''"))
            }
            "set-favorite" => {
                // set-favorite <검색어> <on|off>
                let on = matches!(arg(1).as_str(), "on" | "1" | "true" | "yes" | "y" | "즐겨찾기" | "켜기" | "설정");
                format!("favorite = {}", if on { 1 } else { 0 })
            }
            "set-memo" => {
                // set-memo <검색어> <메모>
                let v = args.get(1).cloned().unwrap_or_default();
                format!("memo = '{}'", v.replace('\'', "''"))
            }
            "add-label" => {
                // add-label <검색어> <라벨>  — labels JSON 배열에 중복 없이 추가
                let v = arg(1);
                if v.is_empty() { return Err("추가할 라벨을 입력하세요".into()); }
                let e = v.replace('\'', "''");
                format!(
                    "labels = CASE WHEN EXISTS(SELECT 1 FROM json_each(CASE WHEN json_valid(labels) THEN labels ELSE '[]' END) WHERE value = '{e}') \
                     THEN labels ELSE json_insert(CASE WHEN json_valid(labels) THEN labels ELSE '[]' END, '$[#]', '{e}') END",
                    e = e
                )
            }
            // ── 배송/원산지 프리셋 (registration) ──
            "set-origin" => {
                // set-origin <검색어> <원산지코드>
                let v = arg(1);
                if v.is_empty() { return Err("원산지코드를 입력하세요".into()); }
                format!("registration = json_set(registration, '$.origin_area_code', '{}')", v.replace('\'', "''"))
            }
            "set-outbound" => {
                // set-outbound <검색어> <일수>
                let n: i64 = arg(1).parse().map_err(|_| "출고소요일은 숫자여야 합니다".to_string())?;
                format!("registration = json_set(registration, '$.outbound_days', {})", n.clamp(0, 90))
            }
            // ── 검색 키워드 (registration, 콤마 구분 문자열에 누적) ──
            "add-keyword" => {
                // add-keyword <검색어> <naver|coupang> <키워드>
                let key = match arg(1).as_str() {
                    "naver" | "네이버" | "스마트스토어" => "naver_keywords",
                    "coupang" | "쿠팡" => "coupang_keywords",
                    _ => return Err("마켓은 naver 또는 coupang 으로 지정하세요".into()),
                };
                let kw = args.get(2).map(|s| s.trim().to_string()).unwrap_or_default();
                if kw.is_empty() { return Err("추가할 키워드를 입력하세요".into()); }
                let e = kw.replace('\'', "''");
                format!(
                    "registration = json_set(registration, '$.{k}', \
                     CASE WHEN COALESCE(json_extract(registration,'$.{k}'),'') = '' THEN '{e}' \
                          WHEN (', ' || json_extract(registration,'$.{k}') || ', ') LIKE '%, {e}, %' THEN json_extract(registration,'$.{k}') \
                          ELSE json_extract(registration,'$.{k}') || ', {e}' END)",
                    k = key, e = e
                )
            }
            // ── 카테고리 (registration, 코드) ──
            "set-category" => {
                // set-category <검색어> <naver|coupang|both> <코드>
                let code = arg(2);
                if code.is_empty() { return Err("카테고리 코드를 입력하세요 (이름→코드는 카테고리 검색으로 확인)".into()); }
                let e = code.replace('\'', "''");
                match arg(1).as_str() {
                    "naver" | "네이버" | "스마트스토어" =>
                        format!("registration = json_set(registration, '$.naver_category_id', '{}')", e),
                    "coupang" | "쿠팡" =>
                        format!("registration = json_set(registration, '$.coupang_category_code', '{}')", e),
                    "both" | "둘다" | "전체" =>
                        format!("registration = json_set(registration, '$.naver_category_id', '{e}', '$.coupang_category_code', '{e}')", e = e),
                    _ => return Err("마켓은 naver·coupang·both 중 하나로 지정하세요".into()),
                }
            }
            // ── 마켓별 상품명 (registration) ──
            "set-market-name" => {
                // set-market-name <검색어> <naver|coupang> <상품명>
                let key = match arg(1).as_str() {
                    "naver" | "네이버" | "스마트스토어" => "naver_name",
                    "coupang" | "쿠팡" => "coupang_name",
                    _ => return Err("마켓은 naver 또는 coupang 으로 지정하세요".into()),
                };
                let name = args.get(2).cloned().unwrap_or_default();
                if name.trim().is_empty() { return Err("상품명을 입력하세요".into()); }
                format!("registration = json_set(registration, '$.{}', '{}')", key, name.trim().replace('\'', "''"))
            }
        other => return Err(format!("지원하지 않는 일괄 명령입니다: {}", other)),
    };
    Ok(sql)
}

#[tauri::command]
async fn app_command(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    command: String,
    args: Vec<String>,
) -> Result<serde_json::Value, String> {
    let mut s = load_settings(&app);
    let arg = |i: usize| args.get(i).map(|v| v.trim().to_string()).unwrap_or_default();
    let msg: String = match command.trim() {
        "history" => {
            // 저장된 도우미 대화 조회 (RAG 소스) — 검색어 있으면 LIKE 매칭, 없으면 최근순
            let q = arg(0);
            let db = lock_db(&state)?;
            let map_row = |r: &rusqlite::Row| {
                Ok(serde_json::json!({
                    "role": r.get::<_, String>(0)?,
                    "content": r.get::<_, String>(1)?,
                    "at": r.get::<_, String>(2)?
                }))
            };
            let rows: Vec<serde_json::Value> = if q.is_empty() {
                let mut stmt = db
                    .prepare("SELECT role, content, created_at FROM assist_messages ORDER BY id DESC LIMIT 30")
                    .map_err(|e| e.to_string())?;
                let out = stmt
                    .query_map([], map_row)
                    .map_err(|e| e.to_string())?
                    .filter_map(|r| r.ok())
                    .collect();
                out
            } else {
                let mut stmt = db
                    .prepare("SELECT role, content, created_at FROM assist_messages WHERE content LIKE ?1 ORDER BY id DESC LIMIT 30")
                    .map_err(|e| e.to_string())?;
                let out = stmt
                    .query_map(params![format!("%{}%", q)], map_row)
                    .map_err(|e| e.to_string())?
                    .filter_map(|r| r.ok())
                    .collect();
                out
            };
            return Ok(serde_json::json!({ "history": rows }));
        }
        "orders" => {
            // 최근 N일 주문 조회·정리 (기본 7일) — 앱이 직접 집계하므로 원문이 외부로 나가지 않는다
            let days: i64 = arg(0).parse().unwrap_or(7).clamp(1, 365);
            let db = lock_db(&state)?;
            let (count, total): (i64, i64) = db
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(amount),0) FROM orders WHERE date >= date('now', ?1)",
                    params![format!("-{} days", days)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, 0));
            let mut by_status = Vec::new();
            if let Ok(mut stmt) = db.prepare(
                "SELECT status, COUNT(*), COALESCE(SUM(amount),0) FROM orders
                 WHERE date >= date('now', ?1) GROUP BY status ORDER BY COUNT(*) DESC",
            ) {
                if let Ok(rows) = stmt.query_map(params![format!("-{} days", days)], |r| {
                    Ok(serde_json::json!({ "status": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?, "amount": r.get::<_, i64>(2)? }))
                }) {
                    by_status = rows.filter_map(|r| r.ok()).collect();
                }
            }
            let mut recent = Vec::new();
            if let Ok(mut stmt) = db.prepare(
                "SELECT date, product, qty, amount, status FROM orders
                 WHERE date >= date('now', ?1) ORDER BY date DESC, id DESC LIMIT 50",
            ) {
                if let Ok(rows) = stmt.query_map(params![format!("-{} days", days)], |r| {
                    Ok(serde_json::json!({
                        "date": r.get::<_, String>(0)?, "product": r.get::<_, String>(1)?,
                        "qty": r.get::<_, i64>(2)?, "amount": r.get::<_, i64>(3)?, "status": r.get::<_, String>(4)?
                    }))
                }) {
                    recent = rows.filter_map(|r| r.ok()).collect();
                }
            }
            return Ok(serde_json::json!({
                "orders": {
                    "days": days, "count": count, "total": total,
                    "by_status": by_status, "recent": recent
                }
            }));
        }
        // ── 일괄 조작 (원본상품) — 기본은 미리보기, args 마지막이 "apply"면 실제 변경 ──
        // rename <검색어> <찾을말> <바꿀말> [apply]  — 상품명 일괄 치환
        // set-price <검색어> <연산> [apply]           — 판매가 (=10000 | +1000 | -500 | *1.1)
        // set-sale-price <검색어> <연산> [apply]       — 할인가(마켓별 sale_price)
        // set-stock <검색어> <수량> [apply]
        "rename" | "set-price" | "set-sale-price" | "set-stock" | "append-name" | "set-margin-price"
        | "set-stage" | "set-favorite" | "set-memo" | "add-label" | "set-origin" | "set-outbound"
        | "add-keyword" | "set-category" | "set-market-name" => {
            let q = arg(0);
            let apply = args.last().map(|s| s == "apply").unwrap_or(false);
            let like = format!("%{}%", q);
            let where_sql = if q.is_empty() { "1=1" } else { "(name LIKE ?1 OR sku LIKE ?1)" };
            let db = lock_db(&state)?;
            // 대상 건수·샘플
            let count: i64 = if q.is_empty() {
                db.query_row("SELECT COUNT(*) FROM master_products", [], |r| r.get(0)).unwrap_or(0)
            } else {
                db.query_row(&format!("SELECT COUNT(*) FROM master_products WHERE {}", where_sql), params![like], |r| r.get(0)).unwrap_or(0)
            };
            if count == 0 {
                return Ok(serde_json::json!({ "batch": { "command": command, "count": 0, "message": "조건에 맞는 상품이 없습니다" } }));
            }
            // 안전핀: 전체 대상(검색어 없음)은 apply를 막고 반드시 좁히도록
            if q.is_empty() && apply {
                return Err("전체 상품 일괄 변경은 위험합니다 — 검색어로 대상을 좁혀 주세요".into());
            }
            // 실행 SQL 구성
            let set_sql: String = batch_set_sql(command.trim(), &args)?;
            if !apply {
                // 미리보기 — 영향 건수 + 샘플 3건
                let mut sample = Vec::new();
                let sql = format!("SELECT name, price FROM master_products WHERE {} ORDER BY id DESC LIMIT 3", where_sql);
                if let Ok(mut stmt) = db.prepare(&sql) {
                    let mapper = |r: &rusqlite::Row| Ok(serde_json::json!({ "name": r.get::<_, String>(0)?, "price": r.get::<_, i64>(1)? }));
                    let rows = if q.is_empty() {
                        stmt.query_map([], mapper).ok().map(|it| it.filter_map(|x| x.ok()).collect())
                    } else {
                        stmt.query_map(params![like], mapper).ok().map(|it| it.filter_map(|x| x.ok()).collect())
                    };
                    sample = rows.unwrap_or_default();
                }
                return Ok(serde_json::json!({
                    "batch": { "command": command, "args": args, "count": count, "sample": sample, "preview": true,
                               "message": format!("{}건이 대상입니다 — 실행하려면 확인하세요", count) }
                }));
            }
            // 실제 적용
            let update_sql = format!("UPDATE master_products SET {} WHERE {}", set_sql, where_sql);
            let n = if q.is_empty() {
                db.execute(&update_sql, []).map_err(|e| e.to_string())?
            } else {
                db.execute(&update_sql, params![like]).map_err(|e| e.to_string())?
            };
            return Ok(serde_json::json!({ "batch": { "command": command, "count": n, "applied": true,
                "message": format!("{}건을 변경했습니다 (마켓 반영은 상세반영/가격·재고 동기화로)", n) } }));
        }
        // ── 옵션 일괄 조작 — 옵션 JSON을 직접 다뤄야 하므로 별도 처리. 기본 미리보기, "apply"로 실행 ──
        // rename-option <검색어> <이전옵션값> <새옵션값> [apply]  — 옵션값 이름 변경 (수집처 연결은 source_value로 보존)
        // set-option-stock <검색어> <옵션값> <재고> [apply]        — 해당 옵션값이 포함된 조합 재고
        // set-option-price <검색어> <옵션값> <추가금> [apply]      — 해당 옵션값이 포함된 조합 추가금
        "rename-option" | "set-option-stock" | "set-option-price" => {
            let q = arg(0);
            if q.is_empty() {
                return Err("검색어로 대상 상품을 지정하세요 (전체 일괄 변경은 막혀 있습니다)".into());
            }
            let opt_val = args.get(1).cloned().unwrap_or_default();
            if opt_val.trim().is_empty() {
                return Err("대상 옵션값을 입력하세요 (예: 화이트)".into());
            }
            let third = args.get(2).cloned().unwrap_or_default();
            let apply = args.last().map(|s| s == "apply").unwrap_or(false);
            let new_val = if command == "rename-option" {
                if third.trim().is_empty() { return Err("새 옵션값을 입력하세요".into()); }
                third.clone()
            } else { String::new() };
            let num: i64 = if command != "rename-option" {
                third.trim().parse().map_err(|_| "수량/금액은 숫자여야 합니다".to_string())?
            } else { 0 };
            let like = format!("%{}%", q);
            let db = lock_db(&state)?;
            let rows: Vec<(i64, String, String)> = {
                let mut stmt = db
                    .prepare("SELECT id, name, options FROM master_products WHERE (name LIKE ?1 OR sku LIKE ?1)")
                    .map_err(|e| e.to_string())?;
                let it = stmt
                    .query_map(params![like], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                    .map_err(|e| e.to_string())?;
                it.filter_map(|x| x.ok()).collect()
            };
            let mut touched: Vec<serde_json::Value> = Vec::new();
            let mut updates: Vec<(i64, String)> = Vec::new();
            for (mid, mname, opts_raw) in rows {
                let (v, hits) =
                    apply_option_batch(command.trim(), &opts_raw, &opt_val, &new_val, num);
                if hits > 0 {
                    touched.push(serde_json::json!({ "name": mname.chars().take(40).collect::<String>(), "matches": hits }));
                    updates.push((mid, v.to_string()));
                }
            }
            if touched.is_empty() {
                return Ok(serde_json::json!({ "batch": { "command": command, "count": 0,
                    "message": format!("옵션값 '{}'을 가진 상품이 없습니다", opt_val) } }));
            }
            if !apply {
                return Ok(serde_json::json!({ "batch": { "command": command, "args": args, "count": touched.len(),
                    "sample": touched.iter().take(5).cloned().collect::<Vec<_>>(), "preview": true,
                    "message": format!("{}개 상품의 옵션이 대상입니다 — 실행하려면 확인하세요", touched.len()) } }));
            }
            let n = updates.len();
            for (mid, new_opts) in updates {
                db.execute("UPDATE master_products SET options = ?1 WHERE id = ?2", params![new_opts, mid])
                    .map_err(|e| e.to_string())?;
            }
            return Ok(serde_json::json!({ "batch": { "command": command, "count": n, "applied": true,
                "message": format!("{}개 상품의 옵션을 변경했습니다 (마켓 반영은 상세반영/동기화로)", n) } }));
        }
        // ── 신규 원본상품 생성 (로컬) — create-product <이름> <가격> [재고] ──
        "create-product" => {
            let name = args.get(0).map(|s| s.trim().to_string()).unwrap_or_default();
            if name.is_empty() { return Err("상품명을 입력하세요 (예: create-product 텀블러 15000)".into()); }
            let price: i64 = args.get(1).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
            let stock: i64 = args.get(2).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
            let sku = format!("SKU-{}", chrono::Local::now().format("%y%m%d%H%M%S%3f"));
            let db = lock_db(&state)?;
            db.execute(
                "INSERT INTO master_products (name, sku, price, stock) VALUES (?1, ?2, ?3, ?4)",
                params![name, sku, price.max(0), stock.max(0)],
            ).map_err(|e| e.to_string())?;
            let id = db.last_insert_rowid();
            return Ok(serde_json::json!({ "batch": { "command": command, "count": 1, "applied": true,
                "message": format!("‘{}’ 상품을 생성했습니다 (id {}). 편집에서 이미지·카테고리·상세를 채운 뒤 업로드하세요", name, id) } }));
        }
        // ── 배포된 마켓 상품에 즉시 반영 (외부 액션) — 미리보기→apply. 검색어 필수 ──
        // market-stop <검색어> [apply]  판매중지 · market-resume 판매재개 · push-stock 재고반영
        "market-stop" | "market-resume" | "push-stock" => {
            let q = arg(0);
            if q.is_empty() { return Err("검색어로 대상 상품을 지정하세요 (전체 일괄은 막혀 있습니다)".into()); }
            let apply = args.last().map(|s| s == "apply").unwrap_or(false);
            let like = format!("%{}%", q);
            let targets: Vec<(i64, String, String)> = {
                let db = lock_db(&state)?;
                let mut stmt = db.prepare(
                    "SELECT p.id, p.name, a.market FROM products p JOIN accounts a ON a.id = p.account_id
                     WHERE (p.name LIKE ?1 OR p.sku LIKE ?1) AND a.market IN ('스마트스토어','쿠팡')
                     ORDER BY p.id DESC LIMIT 50",
                ).map_err(|e| e.to_string())?;
                let it = stmt.query_map(params![like], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
                    .map_err(|e| e.to_string())?;
                it.filter_map(|x| x.ok()).collect()
            };
            if targets.is_empty() {
                return Ok(serde_json::json!({ "batch": { "command": command, "count": 0, "message": "배포된 마켓 상품 중 대상이 없습니다 (먼저 마켓에 업로드해야 합니다)" } }));
            }
            let verb = match command.trim() { "market-stop" => "판매중지", "market-resume" => "판매재개", _ => "재고반영" };
            if !apply {
                let sample: Vec<serde_json::Value> = targets.iter().take(5)
                    .map(|(_, n, m)| serde_json::json!({ "name": n.chars().take(30).collect::<String>(), "market": m })).collect();
                return Ok(serde_json::json!({ "batch": { "command": command, "args": args, "count": targets.len(), "preview": true, "sample": sample,
                    "message": format!("{}건이 대상입니다 — 실행하면 마켓에 즉시 {}됩니다", targets.len(), verb) } }));
            }
            let mut ok = 0usize;
            let mut errs: Vec<String> = Vec::new();
            for (pid, name, _m) in &targets {
                let t = match product_push_target(&state, *pid) { Ok(t) => t, Err(e) => { errs.push(format!("{}: {}", name, e)); continue; } };
                let res = match command.trim() {
                    "market-stop" => markets::set_selling(&t.market, &t.creds, &t.sku, false).await,
                    "market-resume" => markets::set_selling(&t.market, &t.creds, &t.sku, true).await,
                    "push-stock" => markets::push_stock(&t.market, &t.creds, &t.sku, t.stock).await,
                    _ => unreachable!(),
                };
                match res {
                    Ok(_) => {
                        ok += 1;
                        if command.trim() == "market-stop" {
                            let db = lock_db(&state)?;
                            let _ = db.execute("UPDATE products SET status = '판매중지' WHERE id = ?1", params![pid]);
                        }
                    }
                    Err(e) => errs.push(format!("{}: {}", name.chars().take(16).collect::<String>(), e.chars().take(40).collect::<String>())),
                }
            }
            return Ok(serde_json::json!({ "batch": { "command": command, "count": ok, "applied": true,
                "message": format!("{}건 {} 완료{}", ok, verb,
                    if errs.is_empty() { String::new() } else { format!(" · 실패 {}건: {}", errs.len(), errs.iter().take(3).cloned().collect::<Vec<_>>().join("; ")) }) } }));
        }
        // 소싱처 조회 — 소싱처별 요약 + (인자 주면) 해당 소싱처/검색어 상품의 소싱 정보
        // sources [소싱처명 또는 검색어]  예: sources 도매매 · sources 텀블러
        "sources" => {
            let q = arg(0);
            let db = lock_db(&state)?;
            let summary: Vec<serde_json::Value> = {
                let mut stmt = db
                    .prepare(
                        "SELECT COALESCE(NULLIF(source_channel,''),'직접 등록') ch, COUNT(*),
                                SUM(CASE WHEN json_extract(registration,'$.cost_price') IS NOT NULL THEN 1 ELSE 0 END)
                         FROM master_products GROUP BY ch ORDER BY 2 DESC",
                    )
                    .map_err(|e| e.to_string())?;
                let collected: Vec<serde_json::Value> = stmt
                    .query_map([], |r| {
                        Ok(serde_json::json!({
                            "channel": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?,
                            "with_cost": r.get::<_, i64>(2)?
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .filter_map(|r| r.ok())
                    .collect();
                collected
            };
            let mut items: Vec<serde_json::Value> = Vec::new();
            if !q.is_empty() {
                let like = format!("%{}%", q);
                let mut stmt = db
                    .prepare(
                        "SELECT name, COALESCE(NULLIF(source_channel,''),'직접 등록'), price,
                                COALESCE(json_extract(registration,'$.cost_price'), 0),
                                COALESCE(NULLIF(source_url,''), COALESCE(json_extract(registration,'$.source_url'),'')),
                                stock, COALESCE(json_extract(registration,'$.product_type'),'')
                         FROM master_products
                         WHERE source_channel LIKE ?1 OR name LIKE ?1 OR sku LIKE ?1
                         ORDER BY id DESC LIMIT 30",
                    )
                    .map_err(|e| e.to_string())?;
                let collected: Vec<serde_json::Value> = stmt
                    .query_map(params![like], |r| {
                        let price: i64 = r.get(2)?;
                        let cost: i64 = r.get(3)?;
                        let margin = if cost > 0 && price > 0 {
                            ((price - cost) as f64 / cost as f64 * 100.0).round() as i64
                        } else {
                            -1
                        };
                        Ok(serde_json::json!({
                            "name": r.get::<_, String>(0)?, "channel": r.get::<_, String>(1)?,
                            "price": price, "cost": cost, "margin_pct": margin,
                            "url": r.get::<_, String>(4)?, "stock": r.get::<_, i64>(5)?,
                            "type": r.get::<_, String>(6)?
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .filter_map(|r| r.ok())
                    .collect();
                items = collected;
            }
            return Ok(serde_json::json!({ "sources": { "query": q, "summary": summary, "items": items } }));
        }
        "products" => {
            // 원본상품 조회·검색 — 이름/SKU 부분일치, 최대 50건
            let q = arg(0);
            let db = lock_db(&state)?;
            let (total, none_deployed, soldout): (i64, i64, i64) = db
                .query_row(
                    "SELECT COUNT(*),
                            SUM(CASE WHEN NOT EXISTS(SELECT 1 FROM master_uploads u WHERE u.master_id=m.id AND u.uploaded_at!='') THEN 1 ELSE 0 END),
                            SUM(CASE WHEN m.stock=0 THEN 1 ELSE 0 END)
                     FROM master_products m",
                    [],
                    |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0))),
                )
                .unwrap_or((0, 0, 0));
            let mut items = Vec::new();
            let sql = if q.is_empty() {
                "SELECT id, name, sku, price, stock, source_market, image_url FROM master_products ORDER BY id DESC LIMIT 50".to_string()
            } else {
                "SELECT id, name, sku, price, stock, source_market, image_url FROM master_products WHERE name LIKE ?1 OR sku LIKE ?1 ORDER BY id DESC LIMIT 50".to_string()
            };
            if let Ok(mut stmt) = db.prepare(&sql) {
                let map = |r: &rusqlite::Row| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "sku": r.get::<_, String>(2)?,
                        "price": r.get::<_, i64>(3)?, "stock": r.get::<_, i64>(4)?, "source": r.get::<_, String>(5)?,
                        "image": r.get::<_, String>(6)?
                    }))
                };
                let rows = if q.is_empty() {
                    stmt.query_map([], map).ok().map(|it| it.filter_map(|r| r.ok()).collect())
                } else {
                    stmt.query_map(params![format!("%{}%", q)], map).ok().map(|it| it.filter_map(|r| r.ok()).collect())
                };
                items = rows.unwrap_or_default();
            }
            return Ok(serde_json::json!({
                "products": { "total": total, "none_deployed": none_deployed, "soldout": soldout, "items": items }
            }));
        }
        "products-recent" => {
            // 최근 N일 내 등록·수집한 원본상품 ("오늘 등록한 상품" 등). created_at 기준(로컬시각).
            let days: i64 = arg(0).parse().unwrap_or(1).clamp(1, 3650);
            let cutoff = format!("-{} days", days);
            let db = lock_db(&state)?;
            let (total, none_deployed, soldout): (i64, i64, i64) = db
                .query_row(
                    "SELECT COUNT(*),
                            SUM(CASE WHEN NOT EXISTS(SELECT 1 FROM master_uploads u WHERE u.master_id=m.id AND u.uploaded_at!='') THEN 1 ELSE 0 END),
                            SUM(CASE WHEN m.stock=0 THEN 1 ELSE 0 END)
                     FROM master_products m
                     WHERE m.created_at != '' AND m.created_at >= datetime('now','localtime',?1)",
                    params![cutoff],
                    |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0))),
                )
                .unwrap_or((0, 0, 0));
            let mut items = Vec::new();
            if let Ok(mut stmt) = db.prepare(
                "SELECT id, name, sku, price, stock, source_market, image_url, created_at FROM master_products
                 WHERE created_at != '' AND created_at >= datetime('now','localtime',?1)
                 ORDER BY created_at DESC, id DESC LIMIT 50",
            ) {
                let map = |r: &rusqlite::Row| {
                    Ok(serde_json::json!({
                        "id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?, "sku": r.get::<_, String>(2)?,
                        "price": r.get::<_, i64>(3)?, "stock": r.get::<_, i64>(4)?, "source": r.get::<_, String>(5)?,
                        "image": r.get::<_, String>(6)?, "created_at": r.get::<_, String>(7)?
                    }))
                };
                if let Ok(rows) = stmt.query_map(params![cutoff], map) {
                    items = rows.filter_map(|r| r.ok()).collect();
                }
            }
            return Ok(serde_json::json!({
                "products": { "total": total, "none_deployed": none_deployed, "soldout": soldout, "items": items, "recent_days": days }
            }));
        }
        "orders-month" => {
            // orders-month <YYYY-MM> — 해당 월 매출 요약
            let ym = arg(0);
            if ym.len() != 7 || !ym.contains('-') {
                return Err("월은 YYYY-MM 형식으로 입력하세요 (예: 2026-07)".into());
            }
            let db = lock_db(&state)?;
            let (count, total): (i64, i64) = db
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(amount),0) FROM orders WHERE substr(date,1,7)=?1",
                    params![ym],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, 0));
            return Ok(serde_json::json!({ "orders": { "days": ym, "count": count, "total": total, "by_status": [], "recent": [] } }));
        }
        "clear-history" => {
            let db = lock_db(&state)?;
            let n = db.execute("DELETE FROM assist_messages", []).map_err(|e| e.to_string())?;
            return Ok(serde_json::json!({ "ok": true, "cleared": n, "message": format!("대화 기록 {}건을 모두 지웠습니다", n) }));
        }
        // 소싱 추천 — 잘 팔릴 키워드로 도매매(위탁) 상품을 찾아 추천.
        // recommend-sourcing [키워드]  — 키워드 없으면 베스트 키워드 → 최근 판매 상위 순으로 자동 선정
        "recommend-sourcing" => {
            let api_key = s.domeme_api_key.clone();
            if api_key.trim().is_empty() {
                return Err("도매매 API 키가 필요합니다 — 설정에서 저장한 뒤 다시 시도하세요".into());
            }
            let explicit = arg(0);
            let kws: Vec<String> = if !explicit.is_empty() {
                vec![explicit]
            } else {
                let db = lock_db(&state)?;
                // 1순위: snxbest 베스트 키워드
                let mut v: Vec<String> = {
                    let mut stmt = db
                        .prepare("SELECT keyword FROM keywords WHERE source='snxbest' ORDER BY rank, id LIMIT 4")
                        .map_err(|e| e.to_string())?;
                    let it = stmt
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(|e| e.to_string())?;
                    it.filter_map(|x| x.ok()).collect()
                };
                // 2순위: 최근 30일 판매 상위 상품명 앞 두 어절
                if v.is_empty() {
                    let mut stmt = db
                        .prepare(
                            "SELECT product, SUM(qty) q FROM orders
                             WHERE date >= date('now', '-30 days')
                             GROUP BY product ORDER BY q DESC LIMIT 4",
                        )
                        .map_err(|e| e.to_string())?;
                    let it = stmt
                        .query_map([], |r| r.get::<_, String>(0))
                        .map_err(|e| e.to_string())?;
                    v = it
                        .filter_map(|x| x.ok())
                        .map(|nm| nm.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
                        .filter(|k| !k.is_empty())
                        .collect();
                    v.dedup();
                }
                v
            }; // ← 여기서 DB 락 해제 — 아래 await 전에 잡고 있으면 안 된다
            if kws.is_empty() {
                return Err("추천 기준이 없습니다 — 베스트 키워드를 수집하거나 검색어를 직접 주세요 (예: recommend-sourcing 텀블러)".into());
            }
            let mut groups: Vec<serde_json::Value> = Vec::new();
            for kw in kws.iter().take(4) {
                let found = markets::domeme::search_items(&api_key, "kw", kw, 1, 0, 0).await;
                let items: Vec<serde_json::Value> = match found {
                    Ok(v) => v["items"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .take(3)
                        .map(|it| {
                            serde_json::json!({
                                "title": it["title"], "price": it["price"],
                                "itemNo": it["no"], "thumb": it["thumb"], "url": it["url"]
                            })
                        })
                        .collect(),
                    Err(_) => Vec::new(),
                };
                groups.push(serde_json::json!({ "keyword": kw, "items": items }));
            }
            return Ok(serde_json::json!({ "sourcing_reco": { "groups": groups } }));
        }
        "best-keywords" => {
            // snxbest(네이버 쇼핑베스트)로 수집한 인기 키워드 조회
            let db = lock_db(&state)?;
            let mut rows = Vec::new();
            if let Ok(mut stmt) = db.prepare(
                "SELECT keyword, rank FROM keywords WHERE source='snxbest' ORDER BY rank, id LIMIT 100",
            ) {
                if let Ok(it) = stmt.query_map([], |r| {
                    Ok(serde_json::json!({ "keyword": r.get::<_, String>(0)?, "rank": r.get::<_, i64>(1)? }))
                }) {
                    rows = it.filter_map(|r| r.ok()).collect();
                }
            }
            return Ok(serde_json::json!({ "best_keywords": rows }));
        }
        "accounts" => {
            let db = lock_db(&state)?;
            let mut rows = Vec::new();
            if let Ok(mut stmt) = db.prepare(
                "SELECT a.market, a.label, a.connected, b.name
                 FROM accounts a LEFT JOIN businesses b ON b.id=a.business_id ORDER BY a.id",
            ) {
                if let Ok(it) = stmt.query_map([], |r| {
                    Ok(serde_json::json!({
                        "market": r.get::<_, String>(0)?, "label": r.get::<_, String>(1)?,
                        "connected": r.get::<_, i64>(2)? != 0, "business": r.get::<_, Option<String>>(3)?.unwrap_or_default()
                    }))
                }) {
                    rows = it.filter_map(|r| r.ok()).collect();
                }
            }
            return Ok(serde_json::json!({ "accounts": rows }));
        }
        "list" => {
            return Ok(serde_json::json!({
                "ai_model": s.ai_model, "ai_effort": s.ai_effort,
                "domeme_api_key": if s.domeme_api_key.is_empty() { "" } else { "설정됨" },
                "cloudflare_ready": s.cloudflare.ready(),
                "remote_db": s.cloudflare.remote_db,
                "fee_presets": s.fee_presets,
            }));
        }
        "set-margin" => {
            let ptype = arg(0);
            if !["사입", "위탁", "리셀", "구매대행"].contains(&ptype.as_str()) {
                return Err("유형은 사입·위탁·리셀·구매대행 중 하나여야 합니다".into());
            }
            let pct: i64 = arg(1).parse().map_err(|_| "마진%는 숫자여야 합니다".to_string())?;
            s.fee_presets.insert(format!("margin_{}", ptype), vec![pct.clamp(0, 500)]);
            format!("{} 기본 마진을 {}%로 설정했습니다", ptype, pct)
        }
        "set-fee" => {
            let key = arg(0);
            let allowed = ["delivery_charge", "free_ship_over_amount", "return_charge", "exchange_charge"];
            if !allowed.contains(&key.as_str()) {
                return Err(format!("배송비 키는 {} 중 하나여야 합니다", allowed.join("·")));
            }
            let vals: Vec<i64> = arg(1)
                .split([',', ' '])
                .filter(|t| !t.trim().is_empty())
                .filter_map(|t| t.trim().parse().ok())
                .filter(|n: &i64| *n >= 0)
                .take(8)
                .collect();
            if vals.is_empty() {
                return Err("0 이상의 숫자를 쉼표로 구분해 입력하세요".into());
            }
            s.fee_presets.insert(key.clone(), vals.clone());
            format!("{} 프리셋을 {:?}로 설정했습니다", key, vals)
        }
        "set-domeme-key" => {
            let key = arg(0);
            if key.is_empty() {
                return Err("도매매 키를 입력하세요".into());
            }
            s.domeme_api_key = key;
            "도매매 API 키를 저장했습니다".into()
        }
        "set-ai" => {
            s.ai_model = arg(0);
            let effort = arg(1);
            if !effort.is_empty() {
                if !matches!(effort.as_str(), "minimal" | "low" | "medium" | "high") {
                    return Err("에포트는 minimal·low·medium·high 중 하나여야 합니다".into());
                }
                s.ai_effort = effort;
            }
            format!("AI 모델을 '{}'로 설정했습니다", s.ai_model)
        }
        other => return Err(format!("알 수 없는 명령입니다: {}", other)),
    };
    // 변경된 설정 저장 (list는 위에서 이미 반환)
    let file = settings_file(&app);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&file, serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "ok": true, "message": msg }))
}

/// 설정 도우미 — 자연어 요청을 codex가 해석해 실행할 안전한 액션 계획을 세운다.
/// codex가 설치돼 있으면 codex 판단, 없으면 규칙 기반(미충족 항목 순서)으로 폴백.
#[tauri::command]
async fn ai_setup_assist(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    bridge: State<'_, browser_bridge::BrowserBridge>,
    request: String,
) -> Result<serde_json::Value, String> {
    let status = system_status(app.clone(), state.clone(), bridge)?;
    // 사용자 발화 저장 + 관련 과거 대화(RAG) 조회
    let past = {
        let db = lock_db(&state)?;
        let _ = db.execute(
            "INSERT INTO assist_messages (role, content) VALUES ('user', ?1)",
            params![request.trim()],
        );
        // 요청 단어와 겹치는 과거 대화를 최근순으로 — 간이 RAG
        let terms: Vec<String> = request
            .split_whitespace()
            .filter(|w| w.chars().count() >= 2)
            .take(5)
            .map(|w| w.to_string())
            .collect();
        let mut hits: Vec<String> = Vec::new();
        if !terms.is_empty() {
            let like = format!("%{}%", terms.join("%"));
            if let Ok(mut stmt) = db.prepare(
                "SELECT role, content FROM assist_messages WHERE content LIKE ?1 ORDER BY id DESC LIMIT 6",
            ) {
                if let Ok(rows) = stmt.query_map(params![like], |r| {
                    Ok(format!("{}: {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    hits = rows.filter_map(|r| r.ok()).collect();
                }
            }
        }
        hits
    };
    let mut status = status;
    if !past.is_empty() {
        status["past_conversations"] = serde_json::json!(past);
    }
    let status_json = status.to_string();
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    // codex가 있으면 codex 계획, 실패·미설치면 규칙 기반 폴백
    let req = request.clone();
    let plan = if ai::codex_installed() {
        tauri::async_runtime::spawn_blocking(move || {
            ai::plan_setup(&req, &status_json, &ai_model, &ai_effort)
        })
        .await
        .map_err(|e| e.to_string())?
        .ok()
    } else {
        None
    };
    let save_reply = |state: &State<'_, AppState>, v: &serde_json::Value| {
        if let Ok(db) = lock_db(state) {
            if let Some(m) = v["message"].as_str() {
                let _ = db.execute(
                    "INSERT INTO assist_messages (role, content) VALUES ('ai', ?1)",
                    params![m],
                );
            }
        }
    };
    if let Some(p) = plan {
        save_reply(&state, &p);
        return Ok(p);
    }
    // 규칙 기반: checklist에서 미충족 항목을 액션으로 매핑
    let action_for = |key: &str| -> Option<(&str, &str)> {
        match key {
            "ai" => Some(("install_codex", "AI(Codex) 설치")),
            "cloudflare" => Some(("install_wrangler", "Cloudflare wrangler 설치")),
            "domeme" => Some(("open_domeme", "도매매 키 입력·검색")),
            "bridge" => Some(("connect_chrome", "Chrome 확장 연결")),
            "accounts" => Some(("goto_markets", "마켓 계정 연동")),
            _ => None,
        }
    };
    let mut actions = Vec::new();
    if let Some(list) = status["checklist"].as_array() {
        for c in list {
            if c["ok"].as_bool() == Some(false) {
                if let Some((k, label)) = c["key"].as_str().and_then(action_for) {
                    actions.push(serde_json::json!({ "key": k, "label": label }));
                }
            }
        }
    }
    let message = if actions.is_empty() {
        "구동에 필요한 설정이 모두 준비돼 있습니다. 추가로 도울 일이 있으면 말씀해 주세요.".to_string()
    } else {
        format!("미완료 설정 {}개를 찾았습니다. 아래 버튼으로 하나씩 진행할 수 있어요.", actions.len())
    };
    let result = serde_json::json!({ "message": message, "actions": actions, "fallback": true });
    save_reply(&state, &result);
    Ok(result)
}

/// 도우미가 실행할 수 있는 액션 (AST-007). 목록에 없는 키는 모두 Unsupported다.
/// 어떤 값도 마켓에 상품을 새로 등록하지 않는다 — 등록은 사용자가 화면에서 직접 진행한다.
#[derive(Debug, PartialEq, Eq)]
enum SetupAction {
    /// 설정 CLI(app_command) 호출
    Cmd,
    InstallCodex,
    CodexLogin,
    InstallWrangler,
    Unsupported,
}

fn setup_action(key: &str) -> SetupAction {
    match key {
        "cmd" => SetupAction::Cmd,
        "install_codex" => SetupAction::InstallCodex,
        "codex_login" => SetupAction::CodexLogin,
        "install_wrangler" => SetupAction::InstallWrangler,
        _ => SetupAction::Unsupported,
    }
}

/// 도우미 액션 실행 — 화이트리스트된 안전 액션만. 그 외는 프론트가 페이지 이동으로 처리.
/// cmd 액션은 args로 app_command(설정 CLI)를 호출한다.
#[tauri::command]
async fn ai_setup_run(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    key: String,
    args: Option<Vec<String>>,
) -> Result<String, String> {
    if setup_action(&key) == SetupAction::Unsupported {
        return Err("이 액션은 화면에서 직접 진행해 주세요".into());
    }
    if key == "cmd" {
        let mut a = args.unwrap_or_default();
        if a.is_empty() {
            return Err("명령이 비어 있습니다".into());
        }
        let command = a.remove(0);
        let out = app_command(app, state, command, a).await?;
        return Ok(out["message"].as_str().unwrap_or("완료").to_string());
    }
    match key.as_str() {
        "install_codex" => {
            tauri::async_runtime::spawn_blocking(|| {
                ai::ensure_installed()?;
                ai::status().or_else(|_| {
                    ai::login()?;
                    Ok::<String, String>("codex 설치됨 — 브라우저에서 ChatGPT 로그인 후 다시 확인하세요".into())
                })
            })
            .await
            .map_err(|e| e.to_string())?
        }
        "codex_login" => {
            tauri::async_runtime::spawn_blocking(|| ai::login())
                .await
                .map_err(|e| e.to_string())??;
            Ok("브라우저에서 ChatGPT 로그인을 완료해 주세요".into())
        }
        "install_wrangler" => cf_setup_wrangler(app).await,
        _ => Err("이 액션은 화면에서 직접 진행해 주세요".into()),
    }
}

/// 파일/폴더를 OS 파일 탐색기에서 연다 — 앱 데이터 폴더 안(또는 지정 DB/이미지 경로)만 허용.
#[tauri::command]
fn reveal_path(app: tauri::AppHandle, kind: String) -> Result<(), String> {
    let settings = load_settings(&app);
    let data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let target = match kind.as_str() {
        "data" => data_dir,
        "images" => image_dir(&app)?,
        "db" => {
            let f = if settings.db_path.trim().is_empty() {
                data_dir.join("smartku.db")
            } else {
                std::path::PathBuf::from(settings.db_path.trim())
            };
            f.parent().map(|p| p.to_path_buf()).unwrap_or(data_dir)
        }
        "backups" => data_dir.join("backups"),
        _ => return Err("허용되지 않은 경로 종류입니다".into()),
    };
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(&target)
        .spawn()
        .map_err(|e| format!("폴더 열기 실패: {}", e))?;
    Ok(())
}


/// UI로 내보내는 설정 뷰 (COM-006).
/// 설정 화면에서 다시 편집해야 하는 값만 담고, 브리지 페어링 토큰·본사 세션처럼
/// 화면이 편집하지 않는 비밀값은 응답에 포함하지 않는다.
fn app_settings_view(
    s: &AppSettings,
    data_dir: &str,
    effective_image_dir: &str,
    remote_active: bool,
) -> serde_json::Value {
    serde_json::json!({
        "image_dir": s.image_dir,
        "db_path": s.db_path,
        "default_dir": data_dir,
        "effective_image_dir": effective_image_dir,
        "cloudflare": s.cloudflare,
        "ai_model": s.ai_model,
        "ai_effort": s.ai_effort,
        "domeme_api_key": s.domeme_api_key,
        "fee_presets": s.fee_presets,
        "text_presets": s.text_presets,
        "app_version": env!("CARGO_PKG_VERSION"),
        "schema_revision": db::SCHEMA_REVISION,
        "remote_active": remote_active,
    })
}

#[tauri::command]
fn get_app_settings(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let s = load_settings(&app);
    let data_dir = app
        .path()
        .app_data_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let effective = image_dir(&app)?.display().to_string();
    let remote_active = app
        .try_state::<RemoteSync>()
        .map(|r| r.active.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(false);
    Ok(app_settings_view(&s, &data_dir, &effective, remote_active))
}

#[tauri::command]
fn save_app_settings(
    app: tauri::AppHandle,
    image_dir: String,
    db_path: String,
    cloudflare: Option<cloudflare::R2Config>,
    ai_model: Option<String>,
    ai_effort: Option<String>,
    fee_presets: Option<HashMap<String, Vec<i64>>>,
    text_presets: Option<HashMap<String, Vec<String>>>,
    domeme_api_key: Option<String>,
) -> Result<String, String> {
    let image_dir = image_dir.trim().to_string();
    let db_path = db_path.trim().to_string();
    if !image_dir.is_empty() {
        std::fs::create_dir_all(&image_dir)
            .map_err(|e| format!("이미지 폴더를 만들 수 없습니다: {}", e))?;
    }
    if !db_path.is_empty() {
        if let Some(parent) = std::path::Path::new(&db_path).parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("DB 폴더를 만들 수 없습니다: {}", e))?;
        }
    }
    let prev = load_settings(&app);
    let effort = ai_effort.unwrap_or(prev.ai_effort);
    if !effort.is_empty() && !matches!(effort.as_str(), "minimal" | "low" | "medium" | "high") {
        return Err("리즈닝 에포트는 minimal/low/medium/high 중 하나여야 합니다".into());
    }
    let s = AppSettings {
        image_dir,
        db_path: db_path.clone(),
        cloudflare: cloudflare.unwrap_or(prev.cloudflare),
        migrated_to_remote: prev.migrated_to_remote,
        ai_model: ai_model.map(|m| m.trim().to_string()).unwrap_or(prev.ai_model),
        ai_effort: effort,
        browser_bridge_token: prev.browser_bridge_token,
        domeme_api_key: domeme_api_key
            .map(|k| k.trim().to_string())
            .unwrap_or(prev.domeme_api_key),
        fee_presets: fee_presets.unwrap_or(prev.fee_presets),
        text_presets: text_presets.unwrap_or(prev.text_presets),
    };
    let file = settings_file(&app);
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&file, serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    Ok(if db_path.is_empty() {
        "설정이 저장되었습니다".into()
    } else {
        "설정이 저장되었습니다 — DB 경로 변경은 앱을 재시작해야 적용됩니다".into()
    })
}

/* ───────────────────────── 이미지 보관함 ───────────────────────── */

#[derive(Serialize)]
struct ImageFileRow {
    name: String,
    path: String,
    size: u64,
    tags: Vec<String>,
}

#[tauri::command]
fn list_images(app: tauri::AppHandle, state: State<AppState>) -> Result<Vec<ImageFileRow>, String> {
    let dir = image_dir(&app)?;
    let tag_map: HashMap<String, Vec<String>> = {
        let db = lock_db(&state)?;
        let mut stmt = db.prepare("SELECT name, tags FROM image_tags").map_err(|e| e.to_string())?;
        let rows: HashMap<String, Vec<String>> = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .filter_map(|row| row.ok())
            .map(|(name, raw)| (name, serde_json::from_str(&raw).unwrap_or_default()))
            .collect();
        rows
    };
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let tags = tag_map.get(&name).cloned().unwrap_or_default();
        out.push(ImageFileRow { name, path: path.display().to_string(), size, tags });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[tauri::command]
fn save_image_tags(state: State<AppState>, name: String, tags: Vec<String>) -> Result<Vec<String>, String> {
    if name.contains('/') || name.contains('\\') || name.trim().is_empty() {
        return Err("잘못된 파일명입니다".into());
    }
    let mut cleaned = Vec::new();
    for tag in tags {
        let tag = tag.trim().to_lowercase();
        if !tag.is_empty() && tag.len() <= 40 && !cleaned.contains(&tag) {
            cleaned.push(tag);
        }
        if cleaned.len() >= 12 { break; }
    }
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO image_tags (name, tags) VALUES (?1, ?2)
         ON CONFLICT(name) DO UPDATE SET tags = excluded.tags",
        params![name, serde_json::to_string(&cleaned).map_err(|e| e.to_string())?],
    ).map_err(|e| e.to_string())?;
    Ok(cleaned)
}

/// 지시문과 보관함 태그가 맞는 이미지를 참고 이미지로 추천한다.
#[tauri::command]
fn suggest_images_by_tags(state: State<AppState>, instruction: String) -> Result<Vec<String>, String> {
    let query = instruction.to_lowercase();
    if query.trim().is_empty() { return Ok(vec![]); }
    let words: Vec<&str> = query.split(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '/' | '-' | '_' | ':' | ';' | '(' | ')' | '[' | ']'))
        .filter(|w| w.chars().count() >= 2)
        .collect();
    let db = lock_db(&state)?;
    let mut stmt = db.prepare("SELECT name, tags FROM image_tags").map_err(|e| e.to_string())?;
    let mut scored: Vec<(i32, String)> = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .filter_map(|row| row.ok())
        .filter_map(|(name, raw)| {
            let tags: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            let score = tags.iter().map(|tag| {
                if query.contains(tag) { 3 }
                else if words.iter().any(|word| tag.contains(*word) || (*word).contains(tag.as_str())) { 1 }
                else { 0 }
            }).sum::<i32>();
            (score > 0).then_some((score, name))
        }).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(scored.into_iter().take(3).map(|(_, name)| name).collect())
}

/// 파일들을 이미지 보관함 폴더로 복사 (이름 충돌 시 _1, _2 붙임)
#[tauri::command]
fn import_images(app: tauri::AppHandle, paths: Vec<String>) -> Result<usize, String> {
    let dir = image_dir(&app)?;
    let mut copied = 0usize;
    for p in paths {
        let src = std::path::Path::new(&p);
        if !src.is_file() {
            continue;
        }
        let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
        let mut dest = dir.join(format!("{}.{}", stem, ext));
        let mut n = 1;
        while dest.exists() {
            dest = dir.join(format!("{}_{}.{}", stem, n, ext));
            n += 1;
        }
        std::fs::copy(src, &dest).map_err(|e| format!("{} 복사 실패: {}", p, e))?;
        copied += 1;
    }
    Ok(copied)
}

/// 이미지 바이트를 보관함에 저장(이름 충돌 시 숫자 접미사) + R2 즉시 업로드.
/// 반환값은 실제 저장된 파일명.
async fn save_image_to_library(
    app: &tauri::AppHandle,
    _state: &State<'_, AppState>,
    name: &str,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let dir = image_dir(app)?;
    if bytes.is_empty() {
        return Err("빈 파일입니다".into());
    }
    let safe: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') || *c as u32 > 0x7f)
        .collect();
    let safe = if safe.trim().is_empty() { "image.jpg".to_string() } else { safe };
    let path = std::path::Path::new(&safe);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("image").to_string();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("jpg").to_string();
    let mut dest = dir.join(format!("{}.{}", stem, ext));
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{}_{}.{}", stem, n, ext));
        n += 1;
    }
    std::fs::write(&dest, &bytes).map_err(|e| e.to_string())?;
    let fname = dest.file_name().unwrap_or_default().to_string_lossy().to_string();

    // 이미지 R2 업로드는 백그라운드로 — 로컬 저장은 이미 끝났으므로 즉시 반환한다(썸네일 등록 지연 방지).
    // 실패해도 로컬 저장은 유효하며 이후 [URL 발급]/배포에서 재시도된다.
    let cf = load_settings(app).cloudflare;
    if cf.image_ready() {
        let app2 = app.clone();
        let fname2 = fname.clone();
        let content_type = content_type_of(&dest);
        tokio::spawn(async move {
            let key = format!("{}/{}", cloudflare::KEY_IMAGES, cloudflare::safe_key(&fname2));
            let bucket = cf.image_bucket.clone();
            match cloudflare::r2_put(&cf, &bucket, &key, bytes, content_type).await {
                Ok(()) => {
                    let url = format!("{}/{}", cf.image_public_base.trim().trim_end_matches('/'), key);
                    let st = app2.state::<AppState>();
                    if let Ok(db) = st.db.lock() {
                        let _ = db.execute(
                            "INSERT INTO image_urls (name, url) VALUES (?1, ?2)
                             ON CONFLICT(name) DO UPDATE SET url = excluded.url",
                            params![fname2, url],
                        );
                    }
                    drop(st);
                }
                Err(e) => eprintln!("[r2] 백그라운드 이미지 업로드 실패(로컬 저장 완료): {}", e),
            }
        });
    }
    Ok(fname)
}

/// 웹뷰 파일선택으로 받은 이미지 데이터(base64)를 보관함에 저장
#[tauri::command]
async fn import_image_data(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: String,
    data_base64: String,
) -> Result<String, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("이미지 데이터 해석 실패: {}", e))?;
    save_image_to_library(&app, &state, &name, bytes).await
}

async fn download_image_to_library(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    url: &str,
) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|_| "이미지 주소가 올바르지 않습니다")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("http/https 이미지 주소만 가져올 수 있습니다".into());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("Mozilla/5.0")
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(parsed.clone()).send().await
        .map_err(|e| format!("이미지 다운로드 실패: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("이미지 다운로드 실패 ({})", resp.status()));
    }
    let content_type = resp.headers().get("content-type")
        .and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    if bytes.len() > 30 * 1024 * 1024 {
        return Err("이미지가 30MB를 넘습니다".into());
    }
    let mut name = parsed.path_segments().and_then(|mut s| s.next_back())
        .unwrap_or("image").split('?').next().unwrap_or("image").to_string();
    if !name.contains('.') {
        let ext = if content_type.contains("png") { "png" }
            else if content_type.contains("webp") { "webp" }
            else if content_type.contains("gif") { "gif" } else { "jpg" };
        name = format!("{}.{}", name, ext);
    }
    save_image_to_library(app, state, &name, bytes).await
}

/// 원격 이미지 URL을 내려받아 보관함에 저장 — 상세 HTML 속 이미지를 편집하려고 가져올 때 사용.
#[tauri::command]
async fn import_image_from_url(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> Result<String, String> {
    download_image_to_library(&app, &state, &url).await
}

/// 보관함 이미지를 Codex AI로 수정 — 수정본을 새 파일로 보관함에 추가하고 파일명을 반환.
/// 원본 파일은 그대로 둔다.
#[tauri::command]
async fn ai_edit_image(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: String,
    instruction: String,
) -> Result<String, String> {
    let instruction = instruction.trim().to_string();
    if instruction.is_empty() {
        return Err("수정 지시를 입력해 주세요".into());
    }
    let src = image_dir(&app)?.join(&name);
    let src_str = src.to_string_lossy().to_string();
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let edited = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::edit_image(&src_str, &instruction, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())??;

    let bytes = std::fs::read(&edited).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&edited);
    let stem = std::path::Path::new(&name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("image");
    let ext = std::path::Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg");
    save_image_to_library(&app, &state, &format!("{}_ai.{}", stem, ext), bytes).await
}

/// 🪄 상품명·옵션 명칭 AI 정리 — 이름·옵션그룹명·옵션값을 한국 마켓 규격으로 다듬는다.
/// 옵션 개명 시 source_value를 보존해 재수집 매핑이 끊기지 않는다.
#[tauri::command]
async fn ai_tidy_master_names(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
) -> Result<String, String> {
    let (name, options_raw, registration_raw) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT name, options, registration FROM master_products WHERE id=?1",
            params![master_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
        )
        .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?
    };
    let mut options_value = parse_options(&options_raw);
    let groups_payload = |side: &serde_json::Value| -> Vec<serde_json::Value> {
        side["groups"]
            .as_array()
            .map(|gs| {
                gs.iter()
                    .map(|g| {
                        serde_json::json!({
                            "title": g["title"].as_str().unwrap_or(""),
                            "values": g["items"].as_array().map(|a| a.iter().map(|i| i["value"].as_str().unwrap_or("")).collect::<Vec<_>>()).unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let payload = serde_json::json!({
        "name": name,
        "naver": groups_payload(&options_value["naver"]),
        "coupang": groups_payload(&options_value["coupang"]),
    })
    .to_string();
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let out = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::tidy_names(&payload, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())??;
    let res: serde_json::Value =
        serde_json::from_str(&out).map_err(|_| "명칭 정리 결과 해석 실패".to_string())?;
    let mut renamed = 0usize;
    for mk in ["naver", "coupang"] {
        // 그룹별 old→new 값 매핑 (조합 개명에 재사용)
        let mut maps: Vec<std::collections::HashMap<String, String>> = Vec::new();
        if let Some(gs) = options_value[mk]["groups"].as_array_mut() {
            for (gi, g) in gs.iter_mut().enumerate() {
                let new_g = &res[mk][gi];
                let mut map = std::collections::HashMap::new();
                if let Some(t) = new_g["title"].as_str() {
                    let t = t.trim();
                    if !t.is_empty() && g["title"].as_str().unwrap_or("") != t {
                        g["title"] = serde_json::json!(t);
                        renamed += 1;
                    }
                }
                if let Some(items) = g["items"].as_array_mut() {
                    for (ii, it) in items.iter_mut().enumerate() {
                        let old_v = it["value"].as_str().unwrap_or("").to_string();
                        let new_v = new_g["values"][ii].as_str().unwrap_or("").trim().to_string();
                        if !new_v.is_empty() && new_v != old_v {
                            // 원본 연결 보존 — 재수집 매핑은 source_value/source_id로 유지
                            if it["source_value"].as_str().map_or(true, |s| s.is_empty()) {
                                it["source_value"] = serde_json::json!(old_v);
                            }
                            it["value"] = serde_json::json!(new_v.clone());
                            map.insert(old_v, new_v);
                            renamed += 1;
                        }
                    }
                }
                maps.push(map);
            }
        }
        if let Some(cs) = options_value[mk]["combos"].as_array_mut() {
            for c in cs {
                let old_vals = c["values"].clone();
                let mut changed = false;
                if let Some(vals) = c["values"].as_array_mut() {
                    for (gi, v) in vals.iter_mut().enumerate() {
                        if let Some(nv) = v.as_str().and_then(|ov| maps.get(gi).and_then(|m| m.get(ov))) {
                            *v = serde_json::json!(nv);
                            changed = true;
                        }
                    }
                }
                if changed && c["source_values"].as_array().map_or(true, |a| a.is_empty()) {
                    c["source_values"] = old_vals;
                }
            }
        }
    }
    let new_name = res["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&name).to_string();
    let name_changed = new_name != name;
    let mut registration = parse_registration(&registration_raw);
    if name_changed && registration["source_title"].as_str().map_or(true, |s| s.is_empty()) {
        registration["source_title"] = serde_json::json!(name);
    }
    {
        let db = lock_db(&state)?;
        db.execute(
            "UPDATE master_products SET name=?1, options=?2, registration=?3 WHERE id=?4",
            params![
                new_name,
                options_value.to_string(),
                registration.to_string(),
                master_id
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(format!(
        "🪄 명칭 정리 완료 — 상품명 {}, 옵션 명칭 {}건 정리 (원본 연결 보존)",
        if name_changed { "개선" } else { "유지" },
        renamed
    ))
}

/// 상세페이지 소재에서 AI(codex)가 상품 컷을 골라 마켓 규격 썸네일로 만들어 채운다.
/// 대표 포함 10장 상한까지만, 적합한 컷이 없으면 억지로 만들지 않는다.
#[tauri::command]
async fn ai_thumbs_from_detail(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<Vec<String>, String> {
    let (registration_raw, detail_html, image_url, local_images_raw) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT registration, COALESCE(detail_html,''), image_url, COALESCE(local_images,'[]')
             FROM master_products WHERE id=?1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?
    };
    let existing: Vec<String> = serde_json::from_str(&local_images_raw).unwrap_or_default();
    let room = 10usize.saturating_sub(existing.len());
    if room == 0 {
        return Err("이미 10장이 가득 찼습니다".into());
    }
    // 후보 소재: 대표 URL → 수집 상세 이미지 → 상세 HTML의 <img> (중복 제거, 최대 20장)
    fn push_url(urls: &mut Vec<String>, u: &str) {
        let u = u.trim();
        if u.starts_with("http") && !urls.iter().any(|x| x == u) {
            urls.push(u.to_string());
        }
    }
    let reg: serde_json::Value =
        serde_json::from_str(&registration_raw).unwrap_or_else(|_| serde_json::json!({}));
    let mut urls: Vec<String> = Vec::new();
    push_url(&mut urls, &image_url);
    if let Some(arr) = reg["source_detail_images"].as_array() {
        for u in arr {
            if let Some(s) = u.as_str() {
                push_url(&mut urls, s);
            }
        }
    }
    if let Ok(re) = regex::Regex::new(r#"<img[^>]+src=["']?(https?://[^"'\s>]+)"#) {
        for cap in re.captures_iter(&detail_html) {
            push_url(&mut urls, &cap[1]);
        }
    }
    urls.truncate(20);
    if urls.is_empty() {
        return Err("상세페이지에서 가져올 이미지가 없습니다".into());
    }
    // 작업 폴더에 소재 다운로드 — 아이콘·추적 픽셀(3KB 미만)은 제외
    let work = std::env::temp_dir().join(format!(
        "dta_ai_thumbs_{}",
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let mut downloaded = 0usize;
    for (i, u) in urls.iter().enumerate() {
        let Ok(resp) = client.get(u).send().await else { continue };
        if !resp.status().is_success() {
            continue;
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let Ok(bytes) = resp.bytes().await else { continue };
        if bytes.len() < 3_000 {
            continue;
        }
        let ext = if ct.contains("png") {
            "png"
        } else if ct.contains("webp") {
            "webp"
        } else {
            "jpg"
        };
        if std::fs::write(work.join(format!("src_{:02}.{}", i + 1, ext)), &bytes).is_ok() {
            downloaded += 1;
        }
    }
    if downloaded == 0 {
        let _ = std::fs::remove_dir_all(&work);
        return Err("상세 이미지를 받지 못했습니다".into());
    }
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let wd = work.to_string_lossy().to_string();
    let outs = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::thumbs_from_detail(&wd, room, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())?;
    let outs = match outs {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&work);
            return Err(e);
        }
    };
    let mut new_names: Vec<String> = Vec::new();
    for p in outs {
        if let Ok(bytes) = std::fs::read(&p) {
            let fname = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if let Ok(saved) =
                save_image_to_library(&app, &state, &format!("m{}_{}", id, fname), bytes).await
            {
                new_names.push(saved);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    if new_names.is_empty() {
        return Err("적합한 상품 컷을 찾지 못했습니다 — 억지로 만들지 않았습니다".into());
    }
    let merged: Vec<String> = existing
        .iter()
        .cloned()
        .chain(new_names.iter().cloned())
        .take(10)
        .collect();
    {
        let db = lock_db(&state)?;
        db.execute(
            "UPDATE master_products SET local_images=?1 WHERE id=?2",
            params![serde_json::to_string(&merged).map_err(|e| e.to_string())?, id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(new_names)
}

/// AI 작업실 — 채팅 지시 + 참고 이미지(보관함 파일명 or base64 업로드)로
/// 이미지를 생성/수정해 보관함에 저장. 반환값은 새 파일명.
#[tauri::command]
async fn ai_image_studio(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    instruction: String,
    base_name: Option<String>,
    ref_names: Vec<String>,
    upload_images: Vec<serde_json::Value>,
    output_name: Option<String>,
) -> Result<String, String> {
    use base64::Engine;
    let instruction = instruction.trim().to_string();
    if instruction.is_empty() {
        return Err("작업 지시를 입력해 주세요".into());
    }
    let dir = image_dir(&app)?;
    let base = match &base_name {
        Some(n) if !n.trim().is_empty() => {
            let p = dir.join(n.trim());
            if !p.is_file() {
                return Err(format!("원본 이미지를 찾을 수 없습니다: {}", n));
            }
            Some(p)
        }
        _ => None,
    };
    // 참고: 보관함 파일 + 업로드 파일(base64 → temp 저장)
    let mut refs: Vec<std::path::PathBuf> = Vec::new();
    for n in ref_names.iter().take(6) {
        let p = dir.join(n.trim());
        if p.is_file() {
            refs.push(p);
        }
    }
    let up_dir = std::env::temp_dir().join(format!("dta_ai_up_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&up_dir);
    for (i, u) in upload_images.iter().enumerate().take(6) {
        let name = u["name"].as_str().unwrap_or("upload.png");
        let data = u["data_base64"].as_str().unwrap_or("");
        if data.is_empty() {
            continue;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.as_bytes())
            .map_err(|e| format!("업로드 이미지 해석 실패: {}", e))?;
        let ext = std::path::Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png");
        let p = up_dir.join(format!("up{}.{}", i + 1, ext));
        std::fs::write(&p, &bytes).map_err(|e| e.to_string())?;
        refs.push(p);
    }
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::image_studio(&instruction, base.as_deref(), &refs, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())??;

    let bytes = std::fs::read(&result).map_err(|e| e.to_string())?;
    if let Some(parent) = result.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
    let _ = std::fs::remove_dir_all(&up_dir);
    let fname = output_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ai_작업실.png".into());
    save_image_to_library(&app, &state, &fname, bytes).await
}

/// AI 조사 — 웹검색으로 상품/시장/가격 조사 후 마크다운 보고서 반환
#[tauri::command]
async fn ai_research(app: tauri::AppHandle, question: String) -> Result<String, String> {
    let question = question.trim().to_string();
    if question.is_empty() {
        return Err("조사할 내용을 입력해 주세요".into());
    }
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::research(&question, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn content_type_of(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str() {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    }
}

/// 보관함 파일 하나를 공개 URL로 발행 — 전역 캐시 → R2 → 네이버 이미지 저장소 순.
async fn publish_local_image(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    name: &str,
) -> Result<String, String> {
    {
        let db = lock_db(state)?;
        if let Ok(url) = db.query_row(
            "SELECT url FROM image_urls WHERE name = ?1",
            params![name],
            |r| r.get::<_, String>(0),
        ) {
            return Ok(url);
        }
    }
    let dir = image_dir(app)?;
    let path = dir.join(name);
    if path.parent() != Some(dir.as_path()) || !path.is_file() {
        return Err(format!("이미지 파일을 찾을 수 없습니다: {}", name));
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let content_type = content_type_of(&path);
    let cf = load_settings(app).cloudflare;
    let url = if cf.image_ready() {
        let key = format!("{}/{}", cloudflare::KEY_IMAGES, cloudflare::safe_key(name));
        let bucket = cf.image_bucket.clone();
        cloudflare::r2_put(&cf, &bucket, &key, bytes, content_type).await?;
        format!("{}/{}", cf.image_public_base.trim().trim_end_matches('/'), key)
    } else {
        let creds: HashMap<String, String> = {
            let db = lock_db(state)?;
            let creds_json: String = db
                .query_row(
                    "SELECT credentials FROM accounts WHERE market = '스마트스토어' AND connected = 1 LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|_| "이미지 URL 발급에는 설정의 Cloudflare R2 등록 또는 연동된 스마트스토어 계정이 필요합니다".to_string())?;
            serde_json::from_str(&creds_json).unwrap_or_default()
        };
        markets::naver::upload_image_bytes(&creds, bytes, content_type).await?
    };
    {
        let db = lock_db(state)?;
        let _ = db.execute(
            "INSERT INTO image_urls (name, url) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET url = excluded.url",
            params![name, url],
        );
    }
    Ok(url)
}

/// 보관함 이미지를 1000×1000 정사각(흰 여백 패딩, JPEG)으로 변환한 임시 파일 경로.
/// 마켓 썸네일 권장 규격 — macOS 내장 sips 사용 (비율 유지 축소 후 패딩).
fn square_1000_temp(src: &std::path::Path) -> Option<std::path::PathBuf> {
    let out = std::env::temp_dir().join(format!(
        "dta_sq1000_{}_{}.jpg",
        std::process::id(),
        src.file_stem().and_then(|s| s.to_str()).unwrap_or("img")
    ));
    let _ = std::fs::remove_file(&out);
    let ok = std::process::Command::new("sips")
        .args([
            "-s", "format", "jpeg",
            "--resampleHeightWidthMax", "1000",
            "--padToHeightWidth", "1000", "1000",
            "--padColor", "FFFFFF",
        ])
        .arg(src)
        .arg("--out")
        .arg(&out)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok && out.is_file() && std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0) > 0 {
        Some(out)
    } else {
        let _ = std::fs::remove_file(&out);
        None
    }
}

/// 썸네일용 발행 — 1000×1000 정사각으로 변환해 올리고 전역 캐시(image_urls, sq1000: 접두)에 기록.
/// 변환 실패 시 원본 발행으로 폴백한다.
async fn publish_square_thumb(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    name: &str,
) -> Result<String, String> {
    let cache_key = format!("sq1000:{}", name);
    {
        let db = lock_db(state)?;
        if let Ok(url) = db.query_row(
            "SELECT url FROM image_urls WHERE name = ?1",
            params![cache_key],
            |r| r.get::<_, String>(0),
        ) {
            return Ok(url);
        }
    }
    let dir = image_dir(app)?;
    let path = dir.join(name);
    if path.parent() != Some(dir.as_path()) || !path.is_file() {
        return Err(format!("이미지 파일을 찾을 수 없습니다: {}", name));
    }
    let square = match square_1000_temp(&path) {
        Some(p) => p,
        None => return publish_local_image(app, state, name).await, // 변환 실패 — 원본으로
    };
    let bytes = std::fs::read(&square).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&square);
    let cf = load_settings(app).cloudflare;
    let url = if cf.image_ready() {
        let stem = std::path::Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("thumb");
        let key = format!("{}/sq1000-{}.jpg", cloudflare::KEY_IMAGES, cloudflare::safe_key(stem));
        let bucket = cf.image_bucket.clone();
        cloudflare::r2_put(&cf, &bucket, &key, bytes, "image/jpeg").await?;
        format!("{}/{}", cf.image_public_base.trim().trim_end_matches('/'), key)
    } else {
        let creds: HashMap<String, String> = {
            let db = lock_db(state)?;
            let creds_json: String = db
                .query_row(
                    "SELECT credentials FROM accounts WHERE market = '스마트스토어' AND connected = 1 LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .map_err(|_| "이미지 URL 발급에는 설정의 Cloudflare R2 등록 또는 연동된 스마트스토어 계정이 필요합니다".to_string())?;
            serde_json::from_str(&creds_json).unwrap_or_default()
        };
        markets::naver::upload_image_bytes(&creds, bytes, "image/jpeg").await?
    };
    {
        let db = lock_db(state)?;
        let _ = db.execute(
            "INSERT INTO image_urls (name, url) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET url = excluded.url",
            params![cache_key, url],
        );
    }
    Ok(url)
}

/// content-type 또는 URL 확장자에서 이미지 확장자 판별 — 이미지가 아니면 None
fn image_ext_of(content_type: &str, url: &str) -> Option<&'static str> {
    let ct = content_type.split(';').next().unwrap_or("").trim().to_lowercase();
    match ct.as_str() {
        "image/jpeg" | "image/jpg" => return Some("jpg"),
        "image/png" => return Some("png"),
        "image/gif" => return Some("gif"),
        "image/webp" => return Some("webp"),
        "image/bmp" => return Some("bmp"),
        "image/avif" => return Some("avif"),
        _ => {}
    }
    let path = url.split(['?', '#']).next().unwrap_or("");
    match path.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "jpg" | "jpeg" => Some("jpg"),
        "png" => Some("png"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "bmp" => Some("bmp"),
        "avif" => Some("avif"),
        _ => None,
    }
}

/// 외부 이미지 1장을 내려받아 내 R2에 복사하고 공개 URL을 돌려준다.
async fn mirror_one_image(cf: &cloudflare::R2Config, src: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(src)
        .header("User-Agent", "Mozilla/5.0 (Macintosh) AppleWebKit/537.36")
        .send()
        .await
        .map_err(|e| format!("다운로드 실패: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("다운로드 실패: HTTP {}", resp.status()));
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let ext = image_ext_of(&ct, src).ok_or_else(|| format!("이미지가 아닙니다 ({})", ct))?;
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        return Err("빈 응답".into());
    }
    if bytes.len() > 30 * 1024 * 1024 {
        return Err("이미지가 너무 큽니다 (30MB 초과)".into());
    }
    let key = format!(
        "{}/mirror-{}.{}",
        cloudflare::KEY_IMAGES,
        &cloudflare::sha256_hex(&bytes)[..16],
        ext
    );
    let upload_ct = format!("image/{}", if ext == "jpg" { "jpeg" } else { ext });
    cloudflare::r2_put(cf, &cf.image_bucket, &key, bytes.to_vec(), &upload_ct).await?;
    Ok(format!(
        "{}/{}",
        cf.image_public_base.trim().trim_end_matches('/'),
        key
    ))
}

/// detail_html 안의 외부 이미지 URL을 전부 내 R2 주소로 치환.
/// R2 미설정이면 원문 그대로. 개별 실패는 원본 주소를 유지하고 실패 수만 센다.
/// 같은 원본 URL은 mirrored_images 캐시로 재업로드하지 않는다.
async fn mirror_html_images(
    app: &tauri::AppHandle,
    state: &State<'_, AppState>,
    html: &str,
) -> (String, usize, usize) {
    let cf = load_settings(app).cloudflare;
    if !cf.image_ready() || html.trim().is_empty() {
        return (html.to_string(), 0, 0);
    }
    let base = cf.image_public_base.trim().trim_end_matches('/').to_string();
    let mut out = html.to_string();
    let mut converted = 0usize;
    let mut failed = 0usize;
    for src in detail_html::extract_img_srcs(html) {
        if !base.is_empty() && src.starts_with(&base) {
            continue; // 이미 내 R2 주소
        }
        let cached: Option<String> = lock_db(state).ok().and_then(|db| {
            db.query_row(
                "SELECT url FROM mirrored_images WHERE source_url = ?1",
                params![src],
                |r| r.get(0),
            )
            .ok()
        });
        let url = match cached {
            Some(u) => u,
            None => match mirror_one_image(&cf, &src).await {
                Ok(u) => {
                    if let Ok(db) = lock_db(state) {
                        let _ = db.execute(
                            "INSERT INTO mirrored_images (source_url, url) VALUES (?1, ?2)
                             ON CONFLICT(source_url) DO UPDATE SET url = excluded.url",
                            params![src, u],
                        );
                    }
                    u
                }
                Err(_) => {
                    failed += 1;
                    continue;
                }
            },
        };
        out = out.replace(&src, &url);
        converted += 1;
    }
    (out, converted, failed)
}

/// 원본상품 상세 HTML을 정리(불필요 태그 제거·센터정렬)하고 외부 이미지를 내 R2로 복사한 뒤 저장.
#[tauri::command]
async fn clean_master_detail_html(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
    html: Option<String>,
) -> Result<String, String> {
    // 편집기에서 저장 전 textarea 내용을 넘기면 그것을 정리하고, 없으면 DB 값을 쓴다
    let html: String = match html.filter(|h| !h.trim().is_empty()) {
        Some(h) => h,
        None => {
            let db = lock_db(&state)?;
            db.query_row(
                "SELECT detail_html FROM master_products WHERE id = ?1",
                params![master_id],
                |r| r.get(0),
            )
            .map_err(|_| "원본상품을 찾을 수 없습니다".to_string())?
        }
    };
    if html.trim().is_empty() {
        return Ok("상세 HTML이 비어 있습니다 — 정리할 내용이 없습니다".into());
    }
    let cleaned = detail_html::clean(&html);
    let (mirrored, converted, failed) = mirror_html_images(&app, &state, &cleaned).await;
    {
        let db = lock_db(&state)?;
        db.execute(
            "UPDATE master_products SET detail_html = ?1 WHERE id = ?2",
            params![mirrored, master_id],
        )
        .map_err(|e| e.to_string())?;
    }
    let cf_on = load_settings(&app).cloudflare.image_ready();
    let mut msg = format!(
        "🧹 상세 HTML 정리 완료 — 불필요한 태그 제거 + 센터정렬 ({}자 → {}자)",
        html.len(),
        mirrored.len()
    );
    if converted > 0 {
        msg.push_str(&format!(" · 이미지 {}개를 내 R2 주소로 변환", converted));
    }
    if failed > 0 {
        msg.push_str(&format!(" · {}개는 다운로드 실패로 원본 주소 유지", failed));
    }
    if !cf_on {
        msg.push_str(" · R2 미설정이라 이미지 주소는 그대로 두었습니다 (설정 > Cloudflare R2)");
    }
    Ok(msg)
}

/// 🤖 AI 정리 — 상세 이미지(보관함 파일 + HTML의 원격 이미지)를 Codex 비전으로 분류해
/// 광고·쿠폰 이미지를 빼고 순서를 정리하고, 썸네일 추천·옵션 그룹 제안까지 적용한다.
#[tauri::command]
async fn ai_organize_master(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
) -> Result<String, String> {
    let (name, local_images_raw, detail_images_raw, detail_html_raw, options_raw, image_url, org_registration_raw): (
        String, String, String, String, String, String, String,
    ) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT name, local_images, detail_images, detail_html, options, image_url, registration
             FROM master_products WHERE id = ?1",
            params![master_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .map_err(|_| "원본상품을 찾을 수 없습니다".to_string())?
    };
    // 쿠팡 허용 옵션 속성명 — 카테고리가 정해져 있으면 AI가 옵션명을 규격에 정확히 맞춘다.
    // 조회 실패는 무시하고 일반 명사 규칙으로 진행한다 (best-effort).
    let coupang_attrs: String = {
        let reg = parse_registration(&org_registration_raw);
        let cat = registration_string(&reg, "coupang_category_code")
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|c| *c > 0);
        let mut names: Vec<String> = Vec::new();
        if let Some(cat) = cat {
            let creds_opt: Option<HashMap<String, String>> = {
                let db = lock_db(&state)?;
                db.query_row(
                    "SELECT credentials FROM accounts WHERE market = '쿠팡' AND connected = 1 LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
            };
            if let Some(creds) = creds_opt {
                if let Ok(list) = markets::coupang::category_option_attr_names(&creds, cat).await {
                    names = list;
                }
            }
        }
        names.join(", ")
    };
    let local_images: Vec<String> = serde_json::from_str(&local_images_raw).unwrap_or_default();
    let detail_images: Vec<String> = serde_json::from_str(&detail_images_raw).unwrap_or_default();

    // ── 이미지 수집: 보관함 파일(detail_images) 우선 + 상세 HTML의 원격 이미지 다운로드 (최대 8장) ──
    let dir = image_dir(&app)?;
    let tmp = std::env::temp_dir().join(format!("dta_ai_org_dl_{}_{}", std::process::id(), master_id));
    let _ = std::fs::create_dir_all(&tmp);
    let mut imgs: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut src_file: HashMap<String, String> = HashMap::new(); // 첨부명 → detail_images 파일명
    let mut src_url: HashMap<String, String> = HashMap::new(); // 첨부명 → 원격 이미지 URL
    for n in detail_images.iter() {
        if imgs.len() >= 8 {
            break;
        }
        let p = dir.join(n);
        if p.parent() == Some(dir.as_path()) && p.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("png").to_string();
            let an = format!("img{}.{}", imgs.len() + 1, ext);
            src_file.insert(an.clone(), n.clone());
            imgs.push((an, p));
        }
    }
    let html_urls = detail_html::extract_img_srcs(&detail_html_raw);
    if !html_urls.is_empty() && imgs.len() < 8 {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        for u in html_urls.iter() {
            if imgs.len() >= 8 {
                break;
            }
            let resp = match client
                .get(u)
                .header("User-Agent", "Mozilla/5.0 (Macintosh) AppleWebKit/537.36")
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r,
                _ => continue, // 못 받은 이미지는 분류 없이 유지된다
            };
            let ct = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let ext = match image_ext_of(&ct, u) {
                Some(e) => e,
                None => continue,
            };
            let bytes = match resp.bytes().await {
                Ok(b) if !b.is_empty() => b,
                _ => continue,
            };
            let an = format!("img{}.{}", imgs.len() + 1, ext);
            let p = tmp.join(&an);
            if std::fs::write(&p, &bytes).is_err() {
                continue;
            }
            src_url.insert(an.clone(), u.clone());
            imgs.push((an, p));
        }
    }
    let text_only = detail_html::without_imgs(&detail_html_raw);
    if imgs.is_empty() && text_only.trim().is_empty() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("정리할 상세 이미지나 텍스트가 없습니다".into());
    }

    // ── Codex 비전 분류 ──
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    // 현재 옵션 요약 — 외국어 옵션이면 AI가 구조 보존 번역(options_ko)을 돌려준다
    let options_desc = {
        let v = parse_options(&options_raw);
        let side = if v["naver"]["groups"].as_array().map_or(false, |a| !a.is_empty()) {
            "naver"
        } else {
            "coupang"
        };
        let mut lines: Vec<String> = Vec::new();
        if let Some(gs) = v[side]["groups"].as_array() {
            for g in gs {
                let items: Vec<String> = g["items"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|i| i["value"].as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                lines.push(format!(
                    "- {}: {}",
                    g["title"].as_str().unwrap_or("옵션"),
                    items.join(", ")
                ));
            }
        }
        if lines.is_empty() { "(없음)".to_string() } else { lines.join("\n") }
    };
    let (vname, vimgs_in, vtext, vopts, vattrs) =
        (name.clone(), imgs.clone(), text_only.clone(), options_desc, coupang_attrs.clone());
    let verdict = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::organize_master(&vname, &vimgs_in, &vtext, &vopts, &vattrs, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = std::fs::remove_dir_all(&tmp);

    // ── 판정 해석: keep/order, 판정에 안 나온 이미지는 안전하게 유지 ──
    let empty_vec: Vec<serde_json::Value> = Vec::new();
    let vlist = verdict["images"].as_array().unwrap_or(&empty_vec);
    let mut kept: Vec<(i64, String)> = Vec::new();
    let mut dropped_roles: Vec<String> = Vec::new();
    for v in vlist {
        let f = v["file"].as_str().unwrap_or("").to_string();
        if f.is_empty() || !imgs.iter().any(|(an, _)| *an == f) {
            continue;
        }
        if v["keep"].as_bool().unwrap_or(true) {
            kept.push((v["order"].as_i64().unwrap_or(999), f));
        } else {
            dropped_roles.push(v["role"].as_str().unwrap_or("ad").to_string());
        }
    }
    kept.sort_by_key(|k| k.0);
    for (an, _) in &imgs {
        let judged = vlist.iter().any(|v| v["file"].as_str() == Some(an.as_str()));
        if !judged {
            kept.push((1000, an.clone()));
        }
    }

    // ── 적용 1: detail_images(보관함 파일)와 detail_html(원격 이미지 + 텍스트) 재구성 ──
    let new_detail_files: Vec<String> = kept.iter().filter_map(|(_, an)| src_file.get(an).cloned()).collect();
    let kept_urls: Vec<String> = kept.iter().filter_map(|(_, an)| src_url.get(an).cloned()).collect();
    let ai_text = verdict["detail_text"].as_str().unwrap_or("").trim().to_string();
    let text_final = if ai_text.is_empty() {
        detail_html::clean(&text_only)
    } else {
        detail_html::clean(&ai_text)
    };
    let mut new_html = String::new();
    if !kept_urls.is_empty() {
        let stack: Vec<String> = kept_urls
            .iter()
            .map(|u| format!(r#"<img src="{}" style="{}" />"#, u, detail_html::IMG_STYLE))
            .collect();
        new_html = format!("<div style=\"text-align:center\">{}</div>", stack.join("\n"));
    }
    if !text_final.is_empty() {
        if !new_html.is_empty() {
            new_html.push('\n');
        }
        new_html.push_str(&text_final);
    }

    // ── 적용 2: 썸네일 — 지금 썸네일이 전혀 없을 때만 추천을 채운다 ──
    let mut new_image_url = image_url.clone();
    let mut thumb_note = "";
    if let Some(t) = verdict["thumbnail"].as_str() {
        if local_images.is_empty() && image_url.trim().is_empty() {
            if let Some(u) = src_url.get(t) {
                new_image_url = u.clone();
                thumb_note = " · 썸네일 추천 적용";
            }
        }
    }

    // ── 적용 3: 옵션 — 양쪽 마켓 모두 비어 있을 때만 제안을 채운다 ──
    let cur_opts = parse_options(&options_raw);
    let has_opts = ["naver", "coupang"].iter().any(|k| {
        cur_opts[*k]["groups"].as_array().map_or(false, |a| !a.is_empty())
    });
    let mut new_options = options_raw.clone();
    let mut opt_note = String::new();
    if !has_opts {
        if let Some(gs) = verdict["option_groups"].as_array() {
            let groups: Vec<serde_json::Value> = gs
                .iter()
                .take(3)
                .filter_map(|g| {
                    let title = g["title"].as_str().unwrap_or("").trim().to_string();
                    let items: Vec<serde_json::Value> = g["items"]
                        .as_array()
                        .unwrap_or(&empty_vec)
                        .iter()
                        .filter_map(|it| it.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .take(10)
                        .map(|s| serde_json::json!({"value": s, "price": 0, "stock": 0, "image": ""}))
                        .collect();
                    if title.is_empty() || items.is_empty() {
                        None
                    } else {
                        Some(serde_json::json!({"title": title, "items": items}))
                    }
                })
                .collect();
            if !groups.is_empty() {
                let titles: Vec<&str> = groups.iter().map(|g| g["title"].as_str().unwrap_or("")).collect();
                opt_note = format!(" · 옵션 {}그룹 제안({})", groups.len(), titles.join("·"));
                new_options =
                    serde_json::json!({"naver": {"groups": groups}, "coupang": {"groups": groups}}).to_string();
            }
        }
    }

    // ── 적용 3.5: 기존 외국어 옵션의 한국어 번역(options_ko) — 그룹·값 개수가 정확히 일치할 때만
    //    치환한다. 조합(combos)의 값 문자열도 같은 매핑으로 함께 바꿔 연결이 깨지지 않게 한다.
    if let Some(tgs) = verdict["options_ko"].as_array() {
        if !tgs.is_empty() {
            let mut v = parse_options(&new_options);
            let mut renamed = false;
            for mk in ["naver", "coupang"] {
                let Some(groups) = v[mk]["groups"].as_array().cloned() else { continue };
                if groups.is_empty() || groups.len() != tgs.len() {
                    continue;
                }
                let mut maps: Vec<HashMap<String, String>> = Vec::new();
                let mut structure_ok = true;
                for (gi, g) in groups.iter().enumerate() {
                    let old_items = g["items"].as_array().cloned().unwrap_or_default();
                    let new_items = tgs[gi]["items"].as_array().cloned().unwrap_or_default();
                    if old_items.is_empty() || old_items.len() != new_items.len() {
                        structure_ok = false;
                        break;
                    }
                    let mut map = HashMap::new();
                    for (ii, oi) in old_items.iter().enumerate() {
                        let old_v = oi["value"].as_str().unwrap_or("").to_string();
                        let new_v = new_items[ii]
                            .as_str()
                            .map(String::from)
                            .or_else(|| new_items[ii]["value"].as_str().map(String::from))
                            .unwrap_or_default();
                        if old_v.is_empty() || new_v.trim().is_empty() {
                            structure_ok = false;
                            break;
                        }
                        map.insert(old_v, new_v.trim().to_string());
                    }
                    if !structure_ok {
                        break;
                    }
                    maps.push(map);
                }
                if !structure_ok {
                    continue;
                }
                if let Some(gs_mut) = v[mk]["groups"].as_array_mut() {
                    for (gi, g) in gs_mut.iter_mut().enumerate() {
                        if let Some(t) = tgs[gi]["title"].as_str() {
                            if !t.trim().is_empty() {
                                g["title"] = serde_json::json!(t.trim());
                            }
                        }
                        if let Some(items) = g["items"].as_array_mut() {
                            for it in items.iter_mut() {
                                let old_v = it["value"].as_str().unwrap_or("").to_string();
                                let mapped = maps[gi].get(&old_v).cloned();
                                if let Some(nv) = mapped {
                                    // 원본 옵션명 보존 — 수집처(도매매·웹) 가격·품절 매칭의 연결고리
                                    if it["source_value"].as_str().map_or(true, |s| s.is_empty()) {
                                        it["source_value"] = serde_json::json!(old_v);
                                    }
                                    it["value"] = serde_json::json!(nv);
                                }
                            }
                        }
                    }
                }
                if let Some(combos) = v[mk]["combos"].as_array_mut() {
                    for c in combos.iter_mut() {
                        let old_vals = c["values"].clone();
                        let mut renamed_any = false;
                        if let Some(vals) = c["values"].as_array_mut() {
                            for (gi, val) in vals.iter_mut().enumerate() {
                                if gi < maps.len() {
                                    let mapped = val.as_str().and_then(|ov| maps[gi].get(ov)).cloned();
                                    if let Some(nv) = mapped {
                                        *val = serde_json::json!(nv);
                                        renamed_any = true;
                                    }
                                }
                            }
                        }
                        if renamed_any && c["source_values"].as_array().map_or(true, |a| a.is_empty()) {
                            c["source_values"] = old_vals;
                        }
                    }
                }
                renamed = true;
            }
            if renamed {
                new_options = v.to_string();
                opt_note.push_str(" · 옵션명·값 한국어 번역");
            }
        }
    }

    // ── 적용 3.6: 마켓 간 옵션 번역 보완 — 한쪽 마켓만 번역된 경우(예: 쿠팡은 '본품' 그룹이
    //    추가돼 그룹 수 불일치로 건너뜀) 이미 번역된 마켓의 source_value↔value 쌍을 매핑으로
    //    삼아 나머지 마켓의 같은 원본 값을 치환한다. 재실행 시에도 저장된 쌍으로 동작한다.
    {
        let mut v = parse_options(&new_options);
        let mut pair_map: HashMap<String, String> = HashMap::new();
        for mk in ["naver", "coupang"] {
            let Some(gs) = v[mk]["groups"].as_array() else { continue };
            for g in gs {
                let Some(items) = g["items"].as_array() else { continue };
                for it in items {
                    let sv = it["source_value"].as_str().unwrap_or("");
                    let val = it["value"].as_str().unwrap_or("");
                    if !sv.is_empty() && !val.is_empty() && sv != val {
                        pair_map.entry(sv.to_string()).or_insert_with(|| val.to_string());
                    }
                }
            }
        }
        if !pair_map.is_empty() {
            let mut changed = false;
            for mk in ["naver", "coupang"] {
                if let Some(gs_mut) = v[mk]["groups"].as_array_mut() {
                    for g in gs_mut.iter_mut() {
                        if let Some(items) = g["items"].as_array_mut() {
                            for it in items.iter_mut() {
                                let old_v = it["value"].as_str().unwrap_or("").to_string();
                                if let Some(nv) = pair_map.get(&old_v) {
                                    if it["source_value"].as_str().map_or(true, |s| s.is_empty()) {
                                        it["source_value"] = serde_json::json!(old_v);
                                    }
                                    it["value"] = serde_json::json!(nv);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                if let Some(combos) = v[mk]["combos"].as_array_mut() {
                    for c in combos.iter_mut() {
                        let old_vals = c["values"].clone();
                        let mut renamed_any = false;
                        if let Some(vals) = c["values"].as_array_mut() {
                            for val in vals.iter_mut() {
                                let mapped = val.as_str().and_then(|ov| pair_map.get(ov)).cloned();
                                if let Some(nv) = mapped {
                                    *val = serde_json::json!(nv);
                                    renamed_any = true;
                                }
                            }
                        }
                        if renamed_any {
                            changed = true;
                            if c["source_values"].as_array().map_or(true, |a| a.is_empty()) {
                                c["source_values"] = old_vals;
                            }
                        }
                    }
                }
            }
            if changed {
                new_options = v.to_string();
                if !opt_note.contains("옵션명·값 한국어 번역") {
                    opt_note.push_str(" · 옵션값 번역 보완");
                }
            }
        }
    }

    // ── 적용 4: 상품명 개선(전 유형) — 외국어면 번역, 국내(위탁·리셀)도 키워드 나열이면 정리.
    //    AI가 개선 여지가 있을 때만 name_ko를 채우며, 수집 원문은 registration.source_title로 보존된다.
    let mut new_name = name.clone();
    let mut name_note = "";
    if let Some(ko) = verdict["name_ko"].as_str() {
        let ko = ko.trim();
        if !ko.is_empty() && ko != name {
            new_name = ko.chars().take(100).collect();
            name_note = " · 상품명 개선";
        }
    }
    // 쿠팡 노출상품명(규격) — registration.coupang_display_name으로 저장되어
    // apply_registration_profile을 거쳐 쿠팡 등록·상세반영의 displayProductName이 된다
    let coupang_display: String = verdict["name_coupang"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .take(100)
        .collect();

    // ── 저장 ──
    {
        let db = lock_db(&state)?;
        db.execute(
            "UPDATE master_products SET name = ?6, detail_images = ?1, detail_html = ?2, image_url = ?3, options = ?4
             WHERE id = ?5",
            params![
                serde_json::to_string(&new_detail_files).map_err(|e| e.to_string())?,
                new_html,
                new_image_url,
                new_options,
                master_id,
                new_name,
            ],
        )
        .map_err(|e| e.to_string())?;
        // 쿠팡 노출상품명(규격) 저장 — AI가 규격 위반 없는 이름을 만든 경우에만
        if !coupang_display.is_empty() {
            let _ = db.execute(
                "UPDATE master_products
                 SET registration = json_set(registration, '$.coupang_display_name', ?1)
                 WHERE id = ?2",
                params![coupang_display, master_id],
            );
        }
        // 마켓별 상품명 오버라이드(naver_name·coupang_name)가 수집 원문 그대로면 번역된
        // 이름으로 교체 — 안 하면 마스터명은 한국어인데 마켓엔 원문(영어)으로 등록된다.
        // 사용자가 직접 바꾼 마켓별 이름(원문·직전 이름과 다른 값)은 건드리지 않는다.
        for key in ["naver_name", "coupang_name"] {
            let _ = db.execute(
                &format!(
                    "UPDATE master_products
                     SET registration = json_set(registration, '$.{k}', ?1)
                     WHERE id = ?2
                       AND (json_extract(registration, '$.{k}') = ?3
                            OR json_extract(registration, '$.{k}') = json_extract(registration, '$.source_title'))",
                    k = key
                ),
                params![new_name, master_id, name],
            );
        }
    }

    let total = imgs.len();
    let kept_n = kept.len();
    let mut drop_desc = String::new();
    if !dropped_roles.is_empty() {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for r in &dropped_roles {
            let k = match r.as_str() {
                "ad" => "광고",
                "coupon" => "쿠폰",
                "notice" => "안내",
                _ => "기타",
            };
            *counts.entry(k).or_insert(0) += 1;
        }
        let parts: Vec<String> = counts.iter().map(|(k, c)| format!("{} {}장", k, c)).collect();
        drop_desc = format!(" · {} 제거", parts.join("·"));
    }
    Ok(format!(
        "🤖 AI 정리 완료 — 이미지 {}장 중 {}장 유지{}{}{}{} (제거된 이미지의 원본 파일·URL은 지우지 않으므로 복구 가능)",
        total, kept_n, drop_desc, thumb_note, opt_note, name_note
    ))
}

#[tauri::command]
fn delete_image(app: tauri::AppHandle, state: State<AppState>, name: String) -> Result<(), String> {
    let dir = image_dir(&app)?;
    let path = dir.join(&name);
    if path.parent() != Some(dir.as_path()) {
        return Err("잘못된 파일명입니다".into());
    }
    std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    let db = lock_db(&state)?;
    let _ = db.execute("DELETE FROM image_tags WHERE name = ?1", params![name]);
    Ok(())
}

/// 보관함 이미지를 1000×1000 정사각으로 변환해 발급 — 옵션별 이미지·썸네일용
#[tauri::command]
async fn publish_image_square(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<String, String> {
    publish_square_thumb(&app, &state, &name).await
}

/// 보관함 이미지를 네이버 이미지 저장소에 업로드해 공개 URL 발급.
/// 발급된 URL은 3마켓 모두(쿠팡/11번가는 외부 URL 허용) 썸네일·추가이미지로 사용 가능.
#[tauri::command]
async fn publish_image(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<String, String> {
    publish_local_image(&app, &state, &name).await
}

/// 로컬 DB의 일관된 스냅샷(VACUUM INTO)을 Cloudflare R2에 백업
#[tauri::command]
async fn cf_backup_db(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let cf = load_settings(&app).cloudflare;
    if !cf.ready() {
        return Err("설정에서 Cloudflare 계정 ID·Access Key·Secret을 먼저 저장하세요".into());
    }
    let bucket = if cf.db_bucket.trim().is_empty() {
        cf.image_bucket.clone()
    } else {
        cf.db_bucket.clone()
    };
    if bucket.trim().is_empty() {
        return Err("설정에서 백업 버킷명(또는 이미지 버킷명)을 입력하세요".into());
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let tmp = std::env::temp_dir().join(format!("dta_backup_{}.db", stamp));
    {
        // 스냅샷 생성 동안만 DB 락 유지 (업로드는 락 없이)
        let db = lock_db(&state)?;
        let sql = format!(
            "VACUUM INTO '{}'",
            tmp.display().to_string().replace('\'', "''")
        );
        db.execute_batch(&sql)
            .map_err(|e| format!("DB 스냅샷 실패: {}", e))?;
    }
    let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
    let size_kb = bytes.len() / 1024;
    let key = format!("{}/sku-{}.db", cloudflare::KEY_DB_BACKUPS, stamp);
    let result = cloudflare::r2_put(&cf, &bucket, &key, bytes, "application/octet-stream").await;
    let _ = std::fs::remove_file(&tmp);
    result?;
    Ok(format!("☁ DB 백업 완료 — {} ({} KB)", key, size_kb))
}

/// 실제 사용 중인 라이브 DB 파일 경로
fn live_db_path(app: &tauri::AppHandle) -> std::path::PathBuf {
    let settings = load_settings(app);
    if settings.db_path.trim().is_empty() {
        app.path()
            .app_data_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join("smartku.db")
    } else {
        std::path::PathBuf::from(settings.db_path.trim())
    }
}

/// 복구본(백업) 목록 — 로컬 backups 폴더 + 데이터 폴더의 안전 스냅샷을 상품 수와 함께 반환한다.
#[tauri::command]
fn list_db_backups(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let live = live_db_path(&app);
    let parent = live.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut items = Vec::new();
    let mut push_file = |path: std::path::PathBuf| {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        // WAL/SHM 사이드카는 백업이 아니므로 제외
        if name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with(".db-wal") || name.ends_with(".db-shm") {
            return;
        }
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => return,
        };
        if !meta.is_file() {
            return;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        items.push(serde_json::json!({
            "ref": path.display().to_string(),
            "name": name,
            "size_kb": meta.len() / 1024,
            "modified": modified,
        }));
    };
    // backups/ 폴더의 .db
    if let Ok(read) = std::fs::read_dir(parent.join("backups")) {
        for e in read.flatten() {
            if e.path().extension().map_or(false, |x| x == "db") {
                push_file(e.path());
            }
        }
    }
    // 데이터 폴더의 안전 스냅샷(.bak, pre-fix, WIPED 등 .db 계열)
    if let Ok(read) = std::fs::read_dir(&parent) {
        for e in read.flatten() {
            let p = e.path();
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if p.is_file() && n.starts_with("smartku.db.") && (n.contains("bak") || n.contains("pre-") || n.contains("WIPED")) {
                push_file(p);
            }
        }
    }
    // 최신순 정렬
    items.sort_by(|a, b| b["modified"].as_u64().cmp(&a["modified"].as_u64()));
    Ok(serde_json::json!({ "backups": items }))
}

/// 선택한 복구본 미리보기 — 상품/마스터 수와 옵션 보존 수를 읽어 복원 전에 내용을 확인한다.
#[tauri::command]
fn preview_db_backup(path: String) -> Result<serde_json::Value, String> {
    let p = std::path::Path::new(&path);
    if !p.is_file() {
        return Err("복구본 파일을 찾을 수 없습니다".into());
    }
    let conn = rusqlite::Connection::open_with_flags(
        p,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("복구본 열기 실패: {}", e))?;
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap_or(-1) };
    let masters = count("SELECT COUNT(*) FROM master_products");
    if masters < 0 {
        return Err("이 파일은 스마트쿠 백업이 아닙니다(마스터 상품 테이블 없음)".into());
    }
    Ok(serde_json::json!({
        "master_products": masters,
        "master_with_options": count("SELECT COUNT(*) FROM master_products WHERE options != '[]' AND options != ''"),
        "products": count("SELECT COUNT(*) FROM products"),
        "products_with_options": count("SELECT COUNT(*) FROM products WHERE options != '[]' AND options != ''"),
        "orders": count("SELECT COUNT(*) FROM orders"),
    }))
}

/// 복구본 파일이 복원해도 되는 스마트쿠 백업인지 검사한다 (읽기 전용 — 현재 DB를 건드리지 않는다).
/// 반환값은 복구본의 마스터 상품 수. 실패하면 호출자는 어떤 변경도 하지 않고 중단해야 한다.
fn validate_backup_source(src: &std::path::Path) -> Result<i64, String> {
    if !src.is_file() {
        return Err("복구본 파일을 찾을 수 없습니다".into());
    }
    let conn =
        rusqlite::Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("복구본 열기 실패: {}", e))?;
    // 이 앱보다 새 스키마의 백업은 되돌릴 수 없는 역행을 만들 수 있어 거부한다.
    if db::schema_newer_than_app(&conn) {
        return Err(
            "이 복구본은 더 새 버전 앱의 백업입니다 — 앱을 업데이트한 뒤 복원하세요".into(),
        );
    }
    let masters: i64 = conn
        .query_row("SELECT COUNT(*) FROM master_products", [], |r| r.get(0))
        .map_err(|_| "이 파일은 스마트쿠 백업이 아닙니다".to_string())?;
    if masters <= 0 {
        return Err("복구본에 상품 데이터가 없어 복원을 중단했습니다".into());
    }
    Ok(masters)
}

/// 선택한 복구본으로 복원 — 현재 DB를 안전 백업한 뒤 교체하고, 원격에도 반영해 재부팅에도 유지되게 한다.
#[tauri::command]
async fn restore_db_backup(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<serde_json::Value, String> {
    let src = std::path::PathBuf::from(&path);
    if !src.is_file() {
        return Err("복구본 파일을 찾을 수 없습니다".into());
    }
    // 1) 복구본 유효성 검사 — 스마트쿠 DB이고 마스터가 1개 이상이며 스키마가 이 앱보다 새롭지 않아야 한다.
    validate_backup_source(&src)?;
    let live = live_db_path(&app);
    // 2) 현재 DB를 안전 백업 (복원 되돌리기용)
    {
        let parent = live.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let bdir = parent.join("backups");
        let _ = std::fs::create_dir_all(&bdir);
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let safety = bdir.join(format!("smartku-pre-restore-{}.db", stamp));
        let db = lock_db(&state)?;
        let _ = db.execute_batch(&format!(
            "VACUUM INTO '{}'",
            safety.display().to_string().replace('\'', "''")
        ));
    }
    // 3) 복구본 데이터를 활성 연결에 그대로 복사한다(SQLite backup API — 원격/메모리 모드에서도 안전).
    //    주문은 로컬 보존 규칙에 맞춰 현재 것을 유지한 뒤 되돌린다.
    let backup_bytes = std::fs::read(&src).map_err(|e| format!("복구본 읽기 실패: {}", e))?;
    {
        let mut guard = state.db.lock().map_err(|_| "DB 잠금 실패".to_string())?;
        stash_local_orders(&guard)
            .and_then(|_| restore_into(&mut guard, &backup_bytes))
            .and_then(|_| db::init_schema(&guard))
            .and_then(|_| restore_stashed_orders(&guard))
            .map_err(|e| format!("복원 적용 실패: {}", e))?;
    }
    // 라이브 파일에도 반영해 로컬 폴백에서도 유지되게 한다.
    {
        let db = lock_db(&state)?;
        let _ = std::fs::remove_file(live.with_extension("db-wal"));
        let _ = std::fs::remove_file(live.with_extension("db-shm"));
        let _ = std::fs::remove_file(&live);
        let _ = db.execute_batch(&format!(
            "VACUUM INTO '{}'",
            live.display().to_string().replace('\'', "''")
        ));
    }
    // 4) 원격에도 반영 — 재부팅(remote-wins)에도 복원이 유지되게 한다.
    let cf = load_settings(&app).cloudflare;
    let mut remote_msg = "원격 미설정".to_string();
    if cf.ready() {
        let bucket = if cf.db_bucket.trim().is_empty() { cf.image_bucket.clone() } else { cf.db_bucket.clone() };
        if !bucket.trim().is_empty() {
            let tmp = std::env::temp_dir().join(format!("dta_restore_{}.db", std::process::id()));
            let ok = {
                let db = lock_db(&state)?;
                db.execute_batch(&format!(
                    "VACUUM INTO '{}'",
                    tmp.display().to_string().replace('\'', "''")
                )).is_ok()
            };
            if ok {
                if let Ok(bytes) = std::fs::read(&tmp) {
                    match cloudflare::r2_put(&cf, &bucket, cloudflare::KEY_DB_LIVE, bytes, "application/octet-stream").await {
                        Ok(()) => remote_msg = "원격 반영 완료".into(),
                        Err(e) => remote_msg = format!("원격 반영 실패: {}", e),
                    }
                }
                let _ = std::fs::remove_file(&tmp);
            }
        }
    }
    let counts = {
        let db = lock_db(&state)?;
        let c = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap_or(-1) };
        serde_json::json!({
            "master_products": c("SELECT COUNT(*) FROM master_products"),
            "products": c("SELECT COUNT(*) FROM products"),
        })
    };
    eprintln!("[restore] 복원 완료: {} · {}", path, remote_msg);
    Ok(serde_json::json!({ "ok": true, "restored": counts, "remote": remote_msg }))
}

/// 상세 HTML에서 http(s) 이미지 src 추출 (외부 크레이트 없이)
fn extract_img_srcs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['"', '\''] {
        let pat = format!("src={}", quote);
        let mut rest = html;
        while let Some(i) = rest.find(&pat) {
            let after = &rest[i + pat.len()..];
            match after.find(quote) {
                Some(j) => {
                    let url = &after[..j];
                    if url.starts_with("http://") || url.starts_with("https://") {
                        out.push(url.to_string());
                    }
                    rest = &after[j..];
                }
                None => break,
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 로컬의 모든 것을 서버(R2)로 즉시 이전:
/// ① 보관함 이미지 전체 업로드, ② 상품/원본 상세페이지 이미지를 우리 서버로 재호스팅(URL 교체),
/// ③ DB 스냅샷 업로드 + 원격 전용 DB 모드 활성화 (재시작 시 적용).
#[tauri::command]
async fn migrate_all_to_remote(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let cf = load_settings(&app).cloudflare;
    if !cf.image_ready() {
        return Err("설정에서 Cloudflare 계정·키·이미지 버킷·공개 URL을 먼저 저장하세요".into());
    }
    let public_base = cf.image_public_base.trim().trim_end_matches('/').to_string();
    let bucket = cf.image_bucket.clone();
    let mut failures: Vec<String> = Vec::new();

    // ① 보관함 이미지 전체 업로드 (이미 발급된 파일은 건너뜀)
    let dir = image_dir(&app)?;
    let mut lib_uploaded = 0usize;
    let files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "gif" | "webp"
            )
        })
        .collect();
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let cached = {
            let db = lock_db(&state)?;
            db.query_row("SELECT 1 FROM image_urls WHERE name = ?1", params![name], |_| Ok(()))
                .is_ok()
        };
        if cached {
            continue;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                failures.push(format!("{}: {}", name, e));
                continue;
            }
        };
        let key = format!("{}/{}", cloudflare::KEY_IMAGES, cloudflare::safe_key(&name));
        match cloudflare::r2_put(&cf, &bucket, &key, bytes, content_type_of(path)).await {
            Ok(()) => {
                let url = format!("{}/{}", public_base, key);
                let db = lock_db(&state)?;
                let _ = db.execute(
                    "INSERT INTO image_urls (name, url) VALUES (?1, ?2)
                     ON CONFLICT(name) DO UPDATE SET url = excluded.url",
                    params![name, url],
                );
                lib_uploaded += 1;
            }
            Err(e) => failures.push(format!("{}: {}", name, e)),
        }
    }

    // ② 상세페이지 이미지 재호스팅 — 우리 서버(public_base) 밖의 이미지를 내려받아 detail/ 에 업로드하고 URL 교체
    let rows: Vec<(String, i64, String)> = {
        let db = lock_db(&state)?;
        let mut out = Vec::new();
        for (table, sql) in [
            ("products", "SELECT id, detail_html FROM products WHERE detail_html LIKE '%src=%'"),
            ("master_products", "SELECT id, detail_html FROM master_products WHERE detail_html LIKE '%src=%'"),
        ] {
            let mut stmt = db.prepare(sql).map_err(|e| e.to_string())?;
            let found = stmt
                .query_map([], |r| Ok((table.to_string(), r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            out.extend(found);
        }
        out
    };
    let mut url_map: HashMap<String, String> = HashMap::new();
    let mut detail_imgs = 0usize;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    for (_, _, html) in &rows {
        for url in extract_img_srcs(html) {
            if url.starts_with(&public_base) || url_map.contains_key(&url) {
                continue;
            }
            let resp = match client.get(&url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    failures.push(format!("상세 이미지 {}: HTTP {}", url.chars().take(60).collect::<String>(), r.status()));
                    continue;
                }
                Err(e) => {
                    failures.push(format!("상세 이미지 {}: {}", url.chars().take(60).collect::<String>(), e));
                    continue;
                }
            };
            let ct = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            if !ct.starts_with("image/") {
                continue;
            }
            let ext = match ct.as_str() {
                "image/png" => "png",
                "image/gif" => "gif",
                "image/webp" => "webp",
                _ => "jpg",
            };
            let bytes = match resp.bytes().await {
                Ok(b) => b.to_vec(),
                Err(e) => {
                    failures.push(format!("상세 이미지 다운로드 실패: {}", e));
                    continue;
                }
            };
            let ct_static: &'static str = match ext {
                "png" => "image/png",
                "gif" => "image/gif",
                "webp" => "image/webp",
                _ => "image/jpeg",
            };
            let key = format!("{}/{}", cloudflare::KEY_DETAIL, cloudflare::safe_key(&format!("img.{}", ext)));
            match cloudflare::r2_put(&cf, &bucket, &key, bytes, ct_static).await {
                Ok(()) => {
                    url_map.insert(url.clone(), format!("{}/{}", public_base, key));
                    detail_imgs += 1;
                }
                Err(e) => failures.push(format!("상세 이미지 업로드 실패: {}", e)),
            }
        }
    }
    let mut detail_rows_updated = 0usize;
    if !url_map.is_empty() {
        let db = lock_db(&state)?;
        for (table, id, html) in &rows {
            let mut new_html = html.clone();
            for (old, new) in &url_map {
                new_html = new_html.replace(old, new);
            }
            if new_html != *html {
                let sql = format!("UPDATE {} SET detail_html = ?1 WHERE id = ?2", table);
                if db.execute(&sql, params![new_html, id]).is_ok() {
                    detail_rows_updated += 1;
                }
            }
        }
    }

    // ③ DB 스냅샷을 db-live로 업로드 + 원격 전용 모드 활성화
    let db_bucket = if cf.db_bucket.trim().is_empty() {
        cf.image_bucket.clone()
    } else {
        cf.db_bucket.clone()
    };
    let tmp = {
        let db = lock_db(&state)?;
        remote_snapshot(&db, "migrate")?
    };
    let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
    let db_kb = bytes.len() / 1024;
    let up = cloudflare::r2_put(&cf, &db_bucket, cloudflare::KEY_DB_LIVE, bytes, "application/octet-stream").await;
    let _ = std::fs::remove_file(&tmp);
    up?;

    let mut settings = load_settings(&app);
    settings.cloudflare.remote_db = true;
    settings.migrated_to_remote = true;
    store_settings(&app, &settings)?;

    let mut msg = format!(
        "🚚 이전 완료 — 보관함 이미지 {}장, 상세페이지 이미지 {}개 재호스팅(상품 {}건 갱신), DB {} KB 업로드. 원격 전용 DB 모드가 켜졌습니다 — 앱을 재시작하면 서버 DB로 동작합니다.",
        lib_uploaded, detail_imgs, detail_rows_updated, db_kb
    );
    if !failures.is_empty() {
        msg.push_str(&format!(" · ⚠ 실패 {}건: {}", failures.len(), failures.iter().take(3).cloned().collect::<Vec<_>>().join(" / ")));
    }
    Ok(msg)
}

/// wrangler로 Cloudflare 자동 구성 — 로그인 확인, 버킷 생성, 공개 URL 활성화, 설정 저장.
/// 성공 시 저장된 설정을 반환한다 (서버 기본 정책: remote_db도 켠다).
async fn wrangler_provision(app: &tauri::AppHandle) -> Result<AppSettings, String> {
    // wrangler가 없으면 자동 설치 (npm 전역)
    cloudflare::ensure_wrangler().await?;
    let who = match cloudflare::wrangler_run("", vec!["whoami".into()], false).await {
        Ok(t) => t,
        Err(e) => {
            let low = e.to_lowercase();
            if low.contains("not authenticated") || low.contains("login") || low.contains("oauth") {
                if let Ok(path) = cloudflare::wrangler_path() {
                    let _ = std::process::Command::new(path).arg("login").spawn();
                }
                return Err("wrangler 로그인이 필요합니다 — 브라우저에서 로그인을 마친 뒤 이 버튼을 다시 눌러 주세요".into());
            }
            return Err(e);
        }
    };
    let account_id = who
        .split(|c: char| c.is_whitespace() || c == '│' || c == '|')
        .find(|t| t.len() == 32 && t.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or("")
        .to_string();

    let mut notes = Vec::new();
    for b in [cloudflare::BUCKET_IMAGES, cloudflare::BUCKET_DB] {
        match cloudflare::wrangler_run(
            &account_id,
            vec!["r2".into(), "bucket".into(), "create".into(), b.into()],
            false,
        )
        .await
        {
            Ok(_) => notes.push(format!("{} 생성", b)),
            Err(e) => {
                let low = e.to_lowercase();
                if low.contains("already") || low.contains("10004") {
                    notes.push(format!("{} 확인", b));
                } else {
                    return Err(format!("{} 버킷 생성 실패: {}", b, e));
                }
            }
        }
    }

    // 이미지 버킷 공개(dev-url) 활성화 → 실패하면 현재 값 조회로 폴백
    let mut public_base = String::new();
    for sub in ["enable", "get"] {
        let args: Vec<String> = vec![
            "r2".into(), "bucket".into(), "dev-url".into(), sub.into(), cloudflare::BUCKET_IMAGES.into(),
        ];
        if let Ok(out) = cloudflare::wrangler_run(&account_id, args, true).await {
            if let Some(u) = out
                .split_whitespace()
                .map(|t| t.trim_matches(|c: char| c == '\'' || c == '"' || c == '.' || c == ','))
                .find(|t| t.starts_with("https://pub-"))
            {
                public_base = u.to_string();
                break;
            }
        }
    }
    if public_base.is_empty() {
        return Err(format!("공개 URL(dev-url) 활성화에 실패했습니다 — Cloudflare 대시보드에서 {} 버킷의 Public Development URL을 켠 뒤, 공개 URL을 설정에 직접 입력해 주세요", cloudflare::BUCKET_IMAGES));
    }

    let mut settings = load_settings(app);
    settings.cloudflare.use_wrangler = true;
    settings.cloudflare.account_id = account_id;
    settings.cloudflare.image_bucket = cloudflare::BUCKET_IMAGES.into();
    settings.cloudflare.image_public_base = public_base.clone();
    settings.cloudflare.db_bucket = cloudflare::BUCKET_DB.into();
    settings.cloudflare.remote_db = true;
    store_settings(app, &settings)?;
    Ok(settings)
}

/// (수동 재실행용) wrangler 자동 구성 커맨드 — 기본은 첫 실행 시 자동으로 수행된다
#[tauri::command]
async fn cf_setup_wrangler(app: tauri::AppHandle) -> Result<String, String> {
    let settings = wrangler_provision(&app).await?;
    Ok(format!(
        "⚡ wrangler 구성 완료 — 공개 URL {} · 서버 모드는 재시작 시 적용됩니다",
        settings.cloudflare.image_public_base
    ))
}

/* ───────────────────────── 네이버 키워드 수집 (내부 브라우저) ───────────────────────── */

/// kw-* 창의 주입 스크립트가 페이지 본문(JSON)을 보내는 수신 커맨드
#[tauri::command]
fn keyword_payload(inbox: State<KwInbox>, key: String, body: String) -> Result<(), String> {
    inbox
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .insert(key, body);
    Ok(())
}

#[derive(Serialize)]
struct KeywordRow {
    id: i64,
    seed: String,
    keyword: String,
    source: String,
    rank: i64,
}

#[tauri::command]
fn list_keywords(state: State<AppState>) -> Result<Vec<KeywordRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT id, seed, keyword, source, rank FROM keywords
             ORDER BY CASE WHEN rank > 0 THEN rank ELSE 99999 END, id DESC LIMIT 1000",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(KeywordRow {
                id: r.get(0)?,
                seed: r.get(1)?,
                keyword: r.get(2)?,
                source: r.get(3)?,
                rank: r.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn delete_keyword(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM keywords WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────── 카테고리 세트 (대표이름 하나 → 전 마켓 카테고리 코드) ───────────── */

#[derive(serde::Serialize)]
struct CategorySetRow {
    id: i64,
    name: String,
    naver_category_id: String,
    coupang_category_code: String,
    elevenst_category_no: String,
}

#[tauri::command]
fn list_category_sets(state: State<AppState>) -> Result<Vec<CategorySetRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT id, name, naver_category_id, coupang_category_code, elevenst_category_no
             FROM category_sets ORDER BY name",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(CategorySetRow {
                id: r.get(0)?,
                name: r.get(1)?,
                naver_category_id: r.get(2)?,
                coupang_category_code: r.get(3)?,
                elevenst_category_no: r.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn save_category_set(
    state: State<AppState>,
    name: String,
    naver: String,
    coupang: String,
    elevenst: String,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("카테고리 세트 이름을 입력해 주세요.".into());
    }
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO category_sets (name, naver_category_id, coupang_category_code, elevenst_category_no)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET
             naver_category_id = ?2, coupang_category_code = ?3, elevenst_category_no = ?4",
        params![name, naver.trim(), coupang.trim(), elevenst.trim()],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn delete_category_set(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM category_sets WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────── 검색 키워드 라이브러리 (카테고리별 키워드 묶음) ───────────── */

#[derive(Serialize)]
struct KeywordSetRow {
    id: i64,
    name: String,
    naver_category_id: String,
    coupang_category_code: String,
    category_label: String,
    naver_keywords: String,
    coupang_keywords: String,
}

#[tauri::command]
fn list_keyword_sets(state: State<AppState>) -> Result<Vec<KeywordSetRow>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT id, name, naver_category_id, coupang_category_code, category_label,
                    naver_keywords, coupang_keywords
             FROM keyword_sets ORDER BY name",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(KeywordSetRow {
                id: r.get(0)?,
                name: r.get(1)?,
                naver_category_id: r.get(2)?,
                coupang_category_code: r.get(3)?,
                category_label: r.get(4)?,
                naver_keywords: r.get(5)?,
                coupang_keywords: r.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

#[tauri::command]
fn save_keyword_set(
    state: State<AppState>,
    name: String,
    naver_category_id: String,
    coupang_category_code: String,
    category_label: String,
    naver_keywords: String,
    coupang_keywords: String,
) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("키워드 세트 이름을 입력해 주세요.".into());
    }
    let db = lock_db(&state)?;
    db.execute(
        "INSERT INTO keyword_sets
             (name, naver_category_id, coupang_category_code, category_label, naver_keywords, coupang_keywords)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(name) DO UPDATE SET
             naver_category_id = ?2, coupang_category_code = ?3, category_label = ?4,
             naver_keywords = ?5, coupang_keywords = ?6",
        params![
            name,
            naver_category_id.trim(),
            coupang_category_code.trim(),
            category_label.trim(),
            naver_keywords.trim(),
            coupang_keywords.trim()
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
fn delete_keyword_set(state: State<AppState>, id: i64) -> Result<(), String> {
    let db = lock_db(&state)?;
    db.execute("DELETE FROM keyword_sets WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/* ───────────── 마켓 전체 카테고리 동기화 (네이버/쿠팡 → 로컬 DB 캐시) ───────────── */

#[tauri::command]
async fn sync_market_categories(
    _app: tauri::AppHandle,
    state: State<'_, AppState>,
    account_id: i64,
    confirmation: String,
) -> Result<String, String> {
    if confirmation.trim() != "동기화" {
        return Err("카테고리 동기화 확인 문구가 일치하지 않습니다".into());
    }
    let (market, creds) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds)
    };

    let cats = match market.as_str() {
        "스마트스토어" => markets::naver::fetch_categories(&creds).await?,
        "쿠팡" => markets::coupang::fetch_categories(&creds).await?,
        other => return Err(format!("{}는 카테고리 동기화를 지원하지 않습니다", other)),
    };
    if cats.is_empty() {
        return Err("수집된 카테고리가 없습니다".into());
    }

    let mut inserted = 0usize;
    {
        let db = lock_db(&state)?;
        db.execute("DELETE FROM market_categories WHERE market = ?1", params![market])
            .map_err(|e| e.to_string())?;
        let mut stmt = db
            .prepare(
                "INSERT OR REPLACE INTO market_categories (market, code, name, full_name, leaf)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .map_err(|e| e.to_string())?;
        for c in &cats {
            stmt.execute(params![market, c.code, c.name, c.full_name, c.leaf as i64])
                .map_err(|e| e.to_string())?;
            inserted += 1;
        }
    }
    let leaf_count = cats.iter().filter(|c| c.leaf).count();
    Ok(format!(
        "{} 카테고리 {}개 동기화 완료 (리프 {}개) — 중앙 DB에 저장됨",
        market, inserted, leaf_count
    ))
}

#[derive(Serialize)]
struct MarketCategoryRow {
    market: String,
    code: String,
    name: String,
    full_name: String,
    leaf: bool,
}

#[tauri::command]
fn search_market_categories(
    state: State<AppState>,
    market: String,
    query: String,
) -> Result<Vec<MarketCategoryRow>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let db = lock_db(&state)?;
    let like = format!("%{}%", q.replace('%', "").replace('_', ""));
    let mut stmt = db
        .prepare(
            "SELECT market, code, name, full_name, leaf FROM market_categories
             WHERE market = ?1 AND leaf = 1 AND (full_name LIKE ?2 OR code = ?3)
             ORDER BY length(full_name) LIMIT 50",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![market, like, q], |r| {
            Ok(MarketCategoryRow {
                market: r.get(0)?,
                code: r.get(1)?,
                name: r.get(2)?,
                full_name: r.get(3)?,
                leaf: r.get::<_, i64>(4)? != 0,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 카테고리명 정규화: 공백/구분기호 제거 + 소문자
fn norm_cat_name(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '·' | '-' | '(' | ')' | '&' | ','))
        .collect::<String>()
        .to_lowercase()
}

/// 리프명을 '/'·','로 쪼개 정규화 토큰 집합으로 (예: "보온컵/텀블러" → {보온컵, 텀블러})
fn leaf_tokens(name: &str) -> std::collections::HashSet<String> {
    name.split(['/', ','])
        .map(norm_cat_name)
        .filter(|t| !t.is_empty())
        .collect()
}

/// 전체 경로의 토큰 집합 (리프 포함)
fn path_token_set(full: &str) -> std::collections::HashSet<String> {
    full.split('>')
        .flat_map(|seg| seg.split(['/', ',']))
        .map(norm_cat_name)
        .filter(|t| !t.is_empty())
        .collect()
}

type CatRow = (String, String, String); // (code, name, full_name)

/// 문자 바이그램 집합 (정규화 후) — 표기 변형(비오틴/바이오틴, 세탁/세탁기)에 강인한 유사도 신호
fn bigram_set(s: &str) -> std::collections::HashSet<String> {
    let n = norm_cat_name(s);
    let chars: Vec<char> = n.chars().collect();
    if chars.len() < 2 {
        let mut one = std::collections::HashSet::new();
        if !n.is_empty() {
            one.insert(n);
        }
        return one;
    }
    chars.windows(2).map(|w| w.iter().collect()).collect()
}

fn jaccard(a: &std::collections::HashSet<String>, b: &std::collections::HashSet<String>) -> f64 {
    let inter = a.intersection(b).count();
    let union = a.union(b).count().max(1);
    inter as f64 / union as f64
}

/// 상대 마켓 카테고리의 사전계산 메타 (성능용)
struct CatMeta<'a> {
    row: &'a CatRow,
    leaf_bg: std::collections::HashSet<String>,
    leaf_tok: std::collections::HashSet<String>,
    path_tok: std::collections::HashSet<String>,
    full_bg: std::collections::HashSet<String>,
}

struct CatIndex<'a> {
    metas: Vec<CatMeta<'a>>,
    /// 리프명 바이그램 → metas 인덱스 (후보 축소용 역색인)
    by_bigram: HashMap<String, Vec<usize>>,
}

fn build_cat_index(rows: &[CatRow]) -> CatIndex<'_> {
    let mut metas = Vec::with_capacity(rows.len());
    let mut by_bigram: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let m = CatMeta {
            row: r,
            leaf_bg: bigram_set(&r.1),
            leaf_tok: leaf_tokens(&r.1),
            path_tok: path_token_set(&r.2),
            full_bg: bigram_set(&r.2.replace('>', "")),
        };
        for b in &m.leaf_bg {
            by_bigram.entry(b.clone()).or_default().push(i);
        }
        metas.push(m);
    }
    CatIndex { metas, by_bigram }
}

/// 의미 기반 전수 매칭: 리프명 바이그램 유사도 + 경로 토큰/바이그램 유사도 종합 점수.
/// 상위 경로 맥락(부모 토큰 겹침)이 없으면 리프 유사도를 감점해 맥락 맞는 후보가 이기게 한다.
/// (이름만 같은 타분류 대신 "방진마스크"처럼 의미가 가까운 쪽을 선택)
fn best_semantic_match<'a>(
    nname: &str,
    nfull: &str,
    index: &CatIndex<'a>,
    min_leaf_j: f64,
) -> Option<&'a CatRow> {
    let n_bg = bigram_set(nname);
    let n_leaf = leaf_tokens(nname);
    let n_path = path_token_set(nfull);
    let n_parent: std::collections::HashSet<_> =
        n_path.difference(&n_leaf).cloned().collect();
    let n_full_bg = bigram_set(&nfull.replace('>', ""));

    let mut cand_ids: Vec<usize> = Vec::new();
    for b in &n_bg {
        if let Some(v) = index.by_bigram.get(b) {
            for &i in v {
                if !cand_ids.contains(&i) {
                    cand_ids.push(i);
                }
            }
        }
    }

    let mut best: Option<(&CatRow, f64)> = None;
    for i in cand_ids {
        let m = &index.metas[i];
        let leaf_j = jaccard(&n_bg, &m.leaf_bg);
        if leaf_j < min_leaf_j {
            continue; // 리프명이 너무 다르면 후보 제외
        }
        let o_parent: std::collections::HashSet<_> =
            m.path_tok.difference(&m.leaf_tok).cloned().collect();
        let parent_inter = n_parent.intersection(&o_parent).count();
        let ctx = if parent_inter > 0 { 1.0 } else { 0.45 };
        let exact = if norm_cat_name(nname) == norm_cat_name(&m.row.1) { 1.0 } else { 0.0 };
        let path_tok_j = {
            let inter = n_path.intersection(&m.path_tok).count();
            let union = n_path.union(&m.path_tok).count().max(1);
            inter as f64 / union as f64
        };
        let path_j = jaccard(&n_full_bg, &m.full_bg);
        let score = (exact * 2.5 + leaf_j * 3.0) * ctx
            + path_tok_j * 4.0
            + path_j * 2.0
            + (parent_inter.min(3) as f64) * 0.8;
        if best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((m.row, score));
        }
    }
    best.map(|(c, _)| c)
}

/// 마켓 간 카테고리 전수 자동 매핑.
/// 1패스: 네이버 리프 전부에 행 생성 — 의미 매칭(엄격 0.2 → 실패 시 완화 0.08)으로 쿠팡·11번가 연결.
/// 2패스: 1패스에서 커버되지 않은 쿠팡 리프를 역방향(쿠팡→네이버)으로 매칭해 추가 —
///        여러 쿠팡이 같은 네이버로 연결될 수 있다 (스키마 UNIQUE(naver, coupang)).
///        역방향도 실패한 쿠팡 리프는 네이버 빈 값으로 기록해 매칭 조회에서 보이게 한다.
#[tauri::command]
fn link_categories(_app: tauri::AppHandle, state: State<AppState>, confirmation: String) -> Result<String, String> {
    if confirmation.trim() != "매핑" {
        return Err("카테고리 자동 연결 확인 문구가 일치하지 않습니다".into());
    }
    let db = lock_db(&state)?;
    let load = |market: &str| -> Result<Vec<CatRow>, String> {
        let mut stmt = db
            .prepare(
                "SELECT code, name, full_name FROM market_categories WHERE market = ?1 AND leaf = 1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![market], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    };
    let naver = load("스마트스토어")?;
    let coupang = load("쿠팡")?;
    if naver.is_empty() || coupang.is_empty() {
        return Err("먼저 마켓연동에서 네이버·쿠팡 카테고리를 동기화해 주세요.".into());
    }

    let c_idx = build_cat_index(&coupang);
    let n_idx = build_cat_index(&naver);

    // 엄격 → 완화 순서로 매칭 시도
    let match2 = |name: &str, full: &str, idx: &CatIndex| -> (Option<CatRow>, bool) {
        if let Some(m) = best_semantic_match(name, full, idx, 0.2) {
            return (Some(m.clone()), false);
        }
        match best_semantic_match(name, full, idx, 0.08) {
            Some(m) => (Some(m.clone()), true),
            None => (None, false),
        }
    };

    db.execute("DELETE FROM category_links", [])
        .map_err(|e| e.to_string())?;
    let (mut c_strict, mut c_relaxed, mut c_none) = (0usize, 0usize, 0usize);
    let mut covered_coupang: std::collections::HashSet<String> = std::collections::HashSet::new();
    let msg;
    {
        let mut ins = db
            .prepare(
                "INSERT OR REPLACE INTO category_links
                 (naver_code, coupang_code, elevenst_code, name, naver_full, coupang_full, elevenst_full)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )
            .map_err(|e| e.to_string())?;
        // 1패스 — 네이버 리프 전수 (연결이 없어도 행을 만든다)
        for (ncode, nname, nfull) in &naver {
            let (c, c_rel) = match2(nname, nfull, &c_idx);
            match (&c, c_rel) {
                (Some(_), false) => c_strict += 1,
                (Some(_), true) => c_relaxed += 1,
                (None, _) => c_none += 1,
            }
            if let Some(cc) = &c {
                covered_coupang.insert(cc.0.clone());
            }
            ins.execute(params![
                ncode,
                c.as_ref().map(|x| x.0.as_str()).unwrap_or(""),
                "",
                nname,
                nfull,
                c.as_ref().map(|x| x.2.as_str()).unwrap_or(""),
                ""
            ])
            .map_err(|e| e.to_string())?;
        }
        // 2패스 — 미커버 쿠팡 리프 역방향 매핑 (전수 커버)
        let (mut rev_linked, mut rev_none) = (0usize, 0usize);
        for (ccode, cname, cfull) in &coupang {
            if covered_coupang.contains(ccode) {
                continue;
            }
            let (n, _) = match2(cname, cfull, &n_idx);
            if n.is_some() {
                rev_linked += 1;
            } else {
                rev_none += 1;
            }
            ins.execute(params![
                n.as_ref().map(|x| x.0.as_str()).unwrap_or(""),
                ccode,
                "",
                cname,
                n.as_ref().map(|x| x.2.as_str()).unwrap_or(""),
                cfull,
                ""
            ])
            .map_err(|e| e.to_string())?;
        }
        msg = format!(
            "전수 매핑 완료 — 네이버 리프 {}개 전부 기록: 쿠팡 연결 {} (정확 {} · 유사 {}) · 미연결 {} / 쿠팡 리프 {}개 전부 커버: 역방향 추가 {} · 미매칭 {} — 중앙 DB에 저장됨",
            naver.len(),
            c_strict + c_relaxed,
            c_strict,
            c_relaxed,
            c_none,
            coupang.len(),
            rev_linked,
            rev_none
        );
    }
    drop(db);
    Ok(msg)
}

#[tauri::command]
async fn codex_review_category_links(
    state: State<'_, AppState>,
    confirmation: String,
) -> Result<serde_json::Value, String> {
    if confirmation.trim() != "매핑" {
        return Err("Codex 카테고리 검토 확인 문구가 일치하지 않습니다".into());
    }
    let candidates: serde_json::Value = {
        let db = lock_db(&state)?;
        let mut stmt = db.prepare(
            "SELECT naver_code, coupang_code, naver_full, coupang_full
             FROM category_links WHERE naver_code != '' AND coupang_code != ''
             ORDER BY rowid LIMIT 300",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok(serde_json::json!({
            "naver_code": r.get::<_, String>(0)?, "coupang_code": r.get::<_, String>(1)?,
            "naver_full": r.get::<_, String>(2)?, "coupang_full": r.get::<_, String>(3)?
        }))).map_err(|e| e.to_string())?
          .collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        serde_json::Value::Array(rows)
    };
    tauri::async_runtime::spawn_blocking(move || ai::review_category_matches(&candidates))
        .await.map_err(|e| e.to_string())?
}
#[derive(Serialize)]
struct CategoryLinkRow {
    naver_code: String,
    coupang_code: String,
    elevenst_code: String,
    name: String,
    naver_full: String,
    coupang_full: String,
    elevenst_full: String,
}

/// 연결된 카테고리 조회 — 코드(네이버/쿠팡 어느 쪽이든) 또는 이름으로 검색
#[tauri::command]
fn find_category_link(
    state: State<AppState>,
    query: String,
) -> Result<Vec<CategoryLinkRow>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(vec![]);
    }
    let db = lock_db(&state)?;
    let like = format!("%{}%", q.replace('%', "").replace('_', ""));
    let mut stmt = db
        .prepare(
            "SELECT naver_code, coupang_code, elevenst_code, name, naver_full, coupang_full, elevenst_full
             FROM category_links
             WHERE naver_code = ?1 OR coupang_code = ?1 OR elevenst_code = ?1 OR naver_full LIKE ?2
             ORDER BY length(naver_full) LIMIT 30",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![q, like], |r| {
            Ok(CategoryLinkRow {
                naver_code: r.get(0)?,
                coupang_code: r.get(1)?,
                elevenst_code: r.get(2)?,
                name: r.get(3)?,
                naver_full: r.get(4)?,
                coupang_full: r.get(5)?,
                elevenst_full: r.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 카테고리 연결 현황 — 전체 연결 수와 마켓별 코드 보유 수
#[tauri::command]
fn category_link_stats(state: State<AppState>) -> Result<serde_json::Value, String> {
    let db = lock_db(&state)?;
    let (total, coupang, elevenst): (i64, i64, i64) = db
        .query_row(
            "SELECT COUNT(*),
                    SUM(CASE WHEN coupang_code != '' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN elevenst_code != '' THEN 1 ELSE 0 END)
             FROM category_links",
            [],
            |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get::<_, Option<i64>>(2)?.unwrap_or(0))),
        )
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "total": total, "coupang": coupang, "elevenst": elevenst }))
}

#[tauri::command]
fn market_category_counts(state: State<AppState>) -> Result<HashMap<String, i64>, String> {
    let db = lock_db(&state)?;
    let mut stmt = db
        .prepare("SELECT market, COUNT(*) FROM market_categories GROUP BY market")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().collect())
}

/// 원본 카테고리 브라우즈 — 마켓별 전체/검색 (카테고리 메뉴의 원본 조회 탭)
/// offset 페이지네이션 + 전체 건수를 함께 돌려줘 "전부" 볼 수 있게 한다.
#[tauri::command]
fn browse_market_categories(
    state: State<AppState>,
    market: String,
    query: String,
    leaf_only: bool,
    offset: Option<i64>,
) -> Result<serde_json::Value, String> {
    const PAGE: i64 = 1000;
    let db = lock_db(&state)?;
    let q = query.trim();
    let like = format!("%{}%", q.replace('%', "").replace('_', ""));
    let offset = offset.unwrap_or(0).max(0);
    let where_sql = format!(
        "market = ?1 {} {}",
        if q.is_empty() { "" } else { "AND (full_name LIKE ?2 OR code = ?3)" },
        if leaf_only { "AND leaf = 1" } else { "" }
    );
    let total: i64 = {
        let sql = format!("SELECT COUNT(*) FROM market_categories WHERE {}", where_sql);
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        if q.is_empty() {
            stmt.query_row(params![market], |r| r.get(0))
        } else {
            stmt.query_row(params![market, like, q], |r| r.get(0))
        }
        .map_err(|e| e.to_string())?
    };
    let sql = format!(
        "SELECT market, code, name, full_name, leaf FROM market_categories
         WHERE {} ORDER BY full_name LIMIT {} OFFSET {}",
        where_sql, PAGE, offset
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let map_row = |r: &rusqlite::Row| -> rusqlite::Result<MarketCategoryRow> {
        Ok(MarketCategoryRow {
            market: r.get(0)?,
            code: r.get(1)?,
            name: r.get(2)?,
            full_name: r.get(3)?,
            leaf: r.get::<_, i64>(4)? != 0,
        })
    };
    let rows = if q.is_empty() {
        stmt.query_map(params![market], map_row)
    } else {
        stmt.query_map(params![market, like, q], map_row)
    }
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "total": total, "offset": offset, "rows": rows }))
}

/// 매칭 목록 조회 — 기준(naver|coupang)과 검색어로 필터 (카테고리 메뉴의 매칭 조회 탭)
/// 쿠팡 기준일 때는 쿠팡 코드가 있는 연결만, 쿠팡 경로 기준으로 검색·정렬한다.
#[tauri::command]
fn list_category_links(
    state: State<AppState>,
    basis: String,
    query: String,
    offset: Option<i64>,
) -> Result<serde_json::Value, String> {
    const PAGE: i64 = 1000;
    let db = lock_db(&state)?;
    let q = query.trim();
    let like = format!("%{}%", q.replace('%', "").replace('_', ""));
    let offset = offset.unwrap_or(0).max(0);
    let (filter, search_col, order_col) = if basis == "coupang" {
        ("coupang_code != ''", "coupang_full", "coupang_full")
    } else {
        ("naver_code != ''", "naver_full", "naver_full")
    };
    let where_sql = format!(
        "{} {}",
        filter,
        if q.is_empty() {
            String::new()
        } else {
            format!("AND ({} LIKE ?1 OR naver_code = ?2 OR coupang_code = ?2 OR elevenst_code = ?2)", search_col)
        }
    );
    let total: i64 = {
        let sql = format!("SELECT COUNT(*) FROM category_links WHERE {}", where_sql);
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        if q.is_empty() {
            stmt.query_row([], |r| r.get(0))
        } else {
            stmt.query_row(params![like, q], |r| r.get(0))
        }
        .map_err(|e| e.to_string())?
    };
    let sql = format!(
        "SELECT naver_code, coupang_code, elevenst_code, name, naver_full, coupang_full, elevenst_full
         FROM category_links WHERE {}
         ORDER BY {} LIMIT {} OFFSET {}",
        where_sql, order_col, PAGE, offset
    );
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let map_row = |r: &rusqlite::Row| -> rusqlite::Result<CategoryLinkRow> {
        Ok(CategoryLinkRow {
            naver_code: r.get(0)?,
            coupang_code: r.get(1)?,
            elevenst_code: r.get(2)?,
            name: r.get(3)?,
            naver_full: r.get(4)?,
            coupang_full: r.get(5)?,
            elevenst_full: r.get(6)?,
        })
    };
    let rows = if q.is_empty() {
        stmt.query_map([], map_row)
    } else {
        stmt.query_map(params![like, q], map_row)
    }
    .map_err(|e| e.to_string())?
    .collect::<Result<Vec<_>, _>>()
    .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({ "total": total, "offset": offset, "rows": rows }))
}

/// 매칭 수정 — 행(네이버+기존 쿠팡 코드)의 쿠팡/11번가 연결을 사용자가 직접 교체.
/// 코드가 비면 해당 마켓 연결 해제. full_name은 market_categories에서 찾아 채운다.
/// prev_coupang_code: 수정 전 그 행의 쿠팡 코드 — 같은 네이버에 여러 쿠팡이 연결될 수 있어 행 식별에 필요.
#[tauri::command]
fn update_category_link(
    _app: tauri::AppHandle,
    state: State<AppState>,
    naver_code: String,
    coupang_code: String,
    elevenst_code: String,
    prev_coupang_code: Option<String>,
) -> Result<String, String> {
    let db = lock_db(&state)?;
    let lookup = |market: &str, code: &str| -> Result<String, String> {
        if code.is_empty() {
            return Ok(String::new());
        }
        db.query_row(
            "SELECT full_name FROM market_categories WHERE market = ?1 AND code = ?2",
            params![market, code],
            |r| r.get::<_, String>(0),
        )
        .map_err(|_| format!("{} 카테고리 코드 {}를 찾을 수 없습니다 (동기화된 코드만 사용 가능)", market, code))
    };
    let c_full = lookup("쿠팡", coupang_code.trim())?;
    let e_full = lookup("11번가", elevenst_code.trim())?;
    let prev = prev_coupang_code.unwrap_or_default();
    // OR REPLACE: 수정 결과가 기존 (naver, coupang) 쌍과 겹치면 그 행을 대체 (UNIQUE 충돌 방지)
    let n = db
        .execute(
            "UPDATE OR REPLACE category_links SET coupang_code = ?1, coupang_full = ?2,
             elevenst_code = ?3, elevenst_full = ?4 WHERE naver_code = ?5 AND coupang_code = ?6",
            params![coupang_code.trim(), c_full, elevenst_code.trim(), e_full, naver_code, prev],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        if naver_code.trim().is_empty() {
            return Err("수정할 행을 찾지 못했습니다 — 목록을 새로고침한 뒤 다시 시도해 주세요".into());
        }
        // 연결 행이 없으면 새로 만든다 (네이버 원본에서 이름 조회)
        let (name, nfull): (String, String) = db
            .query_row(
                "SELECT name, full_name FROM market_categories WHERE market = '스마트스토어' AND code = ?1",
                params![naver_code],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| format!("네이버 카테고리 코드 {}를 찾을 수 없습니다", naver_code))?;
        db.execute(
            "INSERT OR REPLACE INTO category_links (naver_code, coupang_code, elevenst_code, name, naver_full, coupang_full, elevenst_full)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![naver_code, coupang_code.trim(), c_full, elevenst_code.trim(), e_full, name, nfull],
        )
        .map_err(|e| e.to_string())?;
    }
    drop(db);
    Ok("매칭이 수정되었습니다 (개인 DB에 반영)".into())
}

#[tauri::command]
fn delete_category_link(
    _app: tauri::AppHandle,
    state: State<AppState>,
    naver_code: String,
    coupang_code: Option<String>,
    confirmation: String,
) -> Result<(), String> {
    if confirmation.trim() != "삭제" {
        return Err("카테고리 연결 삭제 확인 문구가 일치하지 않습니다".into());
    }
    {
        let db = lock_db(&state)?;
        // 쿠팡 코드가 오면 그 행만, 없으면(구버전 호출) 네이버 코드의 모든 행 삭제
        match coupang_code {
            Some(cc) => db.execute(
                "DELETE FROM category_links WHERE naver_code = ?1 AND coupang_code = ?2",
                params![naver_code, cc],
            ),
            None => db.execute(
                "DELETE FROM category_links WHERE naver_code = ?1",
                params![naver_code],
            ),
        }
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 자동완성 응답(JSON)에서 키워드 문자열 수집
fn collect_ac_keywords(body: &str, seed: &str) -> Vec<String> {
    let mut found = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        fn walk(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::String(s) => {
                    let t = s.trim();
                    if !t.is_empty() {
                        out.push(t.to_string());
                    }
                }
                serde_json::Value::Array(a) => {
                    for x in a {
                        walk(x, out);
                    }
                }
                _ => {}
            }
        }
        walk(&v["items"], &mut found);
    }
    let mut seen = std::collections::HashSet::new();
    found
        .into_iter()
        .filter(|k| {
            k != seed
                && k.chars().count() <= 60
                && !k.starts_with("http")
                && !k.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ':')
        })
        .filter(|k| seen.insert(k.clone()))
        .take(40)
        .collect()
}

#[derive(Serialize)]
struct KeywordCollectSummary {
    added: usize,
    found: usize,
}

/// 타우리 내부 브라우저(숨김 웹뷰 창)로 네이버 자동완성/쇼핑 자동완성 키워드 수집
#[tauri::command]
async fn collect_keywords(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    inbox: State<'_, KwInbox>,
    seed: String,
) -> Result<KeywordCollectSummary, String> {
    let seed = seed.trim().to_string();
    if seed.is_empty() {
        return Err("시드 키워드를 입력해 주세요".into());
    }
    let enc = urlencoding::encode(&seed).to_string();
    let sources = vec![
        (
            "자동완성",
            format!(
                "https://ac.search.naver.com/nx/ac?q={}&con=1&frm=nv&ans=2&r_format=json&r_enc=UTF-8&q_enc=UTF-8&st=100",
                enc
            ),
        ),
        (
            "쇼핑",
            format!(
                "https://ac.shopping.naver.com/ac?q={}&q_enc=UTF-8&st=111111&frm=shopping&r_format=json&r_enc=UTF-8",
                enc
            ),
        ),
    ];

    let mut collected: Vec<(String, String)> = Vec::new(); // (source, keyword)
    let mut errors: Vec<String> = Vec::new();

    for (idx, (source, url)) in sources.iter().enumerate() {
        let label = format!("kw-{}", idx);
        let key = format!("{}::{}", seed, source);
        let key_json = serde_json::to_string(&key).map_err(|e| e.to_string())?;
        let script = format!(
            r#"(function() {{
  function send() {{
    try {{
      var b = document.body ? (document.body.innerText || document.body.textContent || "") : "";
      if (window.__TAURI__ && window.__TAURI__.core) {{
        window.__TAURI__.core.invoke('keyword_payload', {{ key: {key_json}, body: b }});
      }}
    }} catch (e) {{}}
  }}
  if (document.readyState === 'complete') {{ setTimeout(send, 500); }}
  else {{ window.addEventListener('load', function() {{ setTimeout(send, 500); }}); }}
}})();"#,
            key_json = key_json
        );

        // 기존 창 정리
        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.destroy();
        }

        // 창 생성은 메인 스레드에서
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        {
            let app2 = app.clone();
            let label2 = label.clone();
            let url2 = url.clone();
            let script2 = script.clone();
            app.run_on_main_thread(move || {
                let res = (|| {
                    let parsed = url2
                        .parse::<tauri::Url>()
                        .map_err(|e| e.to_string())?;
                    tauri::WebviewWindowBuilder::new(
                        &app2,
                        &label2,
                        tauri::WebviewUrl::External(parsed),
                    )
                    .title("네이버 키워드 수집")
                    .inner_size(420.0, 320.0)
                    .visible(false)
                    .initialization_script(&script2)
                    .build()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
                })();
                let _ = tx.send(res);
            })
            .map_err(|e| e.to_string())?;
        }
        if let Err(e) = rx.recv().map_err(|e| e.to_string())? {
            errors.push(format!("{}: 창 생성 실패 {}", source, e));
            continue;
        }

        // 응답 대기 (최대 18초)
        let arc = inbox.0.clone();
        let key2 = key.clone();
        let body = tauri::async_runtime::spawn_blocking(move || {
            for _ in 0..60 {
                if let Ok(m) = arc.lock() {
                    if let Some(v) = m.get(&key2) {
                        return Some(v.clone());
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            None
        })
        .await
        .map_err(|e| e.to_string())?;

        if let Some(w) = app.get_webview_window(&label) {
            let _ = w.destroy();
        }

        match body {
            Some(b) => {
                let kws = collect_ac_keywords(&b, &seed);
                if kws.is_empty() {
                    errors.push(format!("{}: 키워드 없음", source));
                }
                for k in kws {
                    collected.push((source.to_string(), k));
                }
            }
            None => errors.push(format!("{}: 응답 시간 초과", source)),
        }
    }

    if collected.is_empty() {
        return Err(format!("키워드를 수집하지 못했습니다 ({})", errors.join(" / ")));
    }

    let found = collected.len();
    let mut added = 0usize;
    {
        let db = lock_db(&state)?;
        for (source, keyword) in &collected {
            let n = db
                .execute(
                    "INSERT OR IGNORE INTO keywords (seed, keyword, source) VALUES (?1, ?2, ?3)",
                    params![seed, keyword, source],
                )
                .map_err(|e| e.to_string())?;
            added += n;
        }
    }
    Ok(KeywordCollectSummary { added, found })
}

/* ───────────────────────── 연동: 재고·품절 마켓 반영 ───────────────────────── */

struct ProductPushTarget {
    sku: String,
    stock: i64,
    market: String,
    creds: HashMap<String, String>,
}

fn product_push_target(
    state: &State<'_, AppState>,
    product_id: i64,
) -> Result<ProductPushTarget, String> {
    let db = lock_db(state)?;
    db.query_row(
        "SELECT p.sku, p.stock, a.market, a.credentials
         FROM products p JOIN accounts a ON a.id = p.account_id
         WHERE p.id = ?1",
        params![product_id],
        |r| {
            let creds_json: String = r.get(3)?;
            Ok(ProductPushTarget {
                sku: r.get(0)?,
                stock: r.get(1)?,
                market: r.get(2)?,
                creds: serde_json::from_str(&creds_json).unwrap_or_default(),
            })
        },
    )
    .map_err(|_| "상품을 찾을 수 없습니다".to_string())
}

/// 로컬 재고 수량을 해당 마켓에 반영
#[tauri::command]
async fn push_stock(state: State<'_, AppState>, product_id: i64) -> Result<String, String> {
    let t = product_push_target(&state, product_id)?;
    markets::push_stock(&t.market, &t.creds, &t.sku, t.stock).await
}

/// 마켓 판매중지(품절)/판매재개 + 로컬 상태 갱신
#[tauri::command]
async fn push_selling(
    state: State<'_, AppState>,
    product_id: i64,
    on: bool,
) -> Result<String, String> {
    let t = product_push_target(&state, product_id)?;
    let msg = markets::set_selling(&t.market, &t.creds, &t.sku, on).await?;
    {
        let db = lock_db(&state)?;
        let status = if on { stock_status(t.stock).to_string() } else { "판매중지".to_string() };
        db.execute(
            "UPDATE products SET status = ?1 WHERE id = ?2",
            params![status, product_id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(msg)
}

#[derive(Serialize)]
struct SoldoutResult {
    product: String,
    market: String,
    label: String,
    ok: bool,
    message: String,
}

/// 재고 0인 상품 전체를 각 마켓에 품절(판매중지) 일괄 반영 — 연동 중인 계정만
#[tauri::command]
async fn sync_soldout_all(state: State<'_, AppState>) -> Result<Vec<SoldoutResult>, String> {
    struct Row {
        id: i64,
        name: String,
        sku: String,
        market: String,
        label: String,
        creds: HashMap<String, String>,
    }
    let rows: Vec<Row> = {
        let db = lock_db(&state)?;
        let mut stmt = db
            .prepare(
                "SELECT p.id, p.name, p.sku, a.market, a.label, a.credentials
                 FROM products p JOIN accounts a ON a.id = p.account_id
                 WHERE p.stock = 0 AND a.connected = 1
                 ORDER BY p.id LIMIT 50",
            )
            .map_err(|e| e.to_string())?;
        let list = stmt
            .query_map([], |r| {
                let creds_json: String = r.get(5)?;
                Ok(Row {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    sku: r.get(2)?,
                    market: r.get(3)?,
                    label: r.get(4)?,
                    creds: serde_json::from_str(&creds_json).unwrap_or_default(),
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        list
    };
    if rows.is_empty() {
        return Err("품절(재고 0) 상태인 연동 계정 상품이 없습니다".into());
    }

    let mut results = Vec::new();
    for row in &rows {
        match markets::set_selling(&row.market, &row.creds, &row.sku, false).await {
            Ok(msg) => {
                let db = lock_db(&state)?;
                let _ = db.execute(
                    "UPDATE products SET status = '판매중지' WHERE id = ?1",
                    params![row.id],
                );
                results.push(SoldoutResult {
                    product: row.name.clone(),
                    market: row.market.clone(),
                    label: row.label.clone(),
                    ok: true,
                    message: msg,
                });
            }
            Err(e) => results.push(SoldoutResult {
                product: row.name.clone(),
                market: row.market.clone(),
                label: row.label.clone(),
                ok: false,
                message: e,
            }),
        }
    }
    Ok(results)
}

/// 쿠팡 출고지/반품지 조회 (상품등록 기본값 채우기용)
#[tauri::command]
async fn coupang_places(
    state: State<'_, AppState>,
    account_id: i64,
) -> Result<serde_json::Value, String> {
    let (market, creds) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds)
    };
    if market != "쿠팡" {
        return Err("쿠팡 계정에서만 사용할 수 있습니다".into());
    }
    markets::coupang::list_places(&creds).await
}

/// 네이버 판매자 주소록 조회 — 출고지/반품지 주소록 ID를 모달에서 골라 연결
#[tauri::command]
async fn naver_places(
    state: State<'_, AppState>,
    account_id: i64,
) -> Result<serde_json::Value, String> {
    let (market, creds) = {
        let db = lock_db(&state)?;
        let (market, creds_json): (String, String) = db
            .query_row(
                "SELECT market, credentials FROM accounts WHERE id = ?1",
                params![account_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| "계정을 찾을 수 없습니다".to_string())?;
        let creds: HashMap<String, String> =
            serde_json::from_str(&creds_json).unwrap_or_default();
        (market, creds)
    };
    if market != "스마트스토어" {
        return Err("스마트스토어 계정에서만 사용할 수 있습니다".into());
    }
    markets::naver::fetch_addressbooks(&creds).await
}

#[derive(Serialize)]
struct CoupangCategoryPolicy {
    option_names: Vec<String>,
    notice_names: Vec<String>,
    option_rules: Vec<CoupangOptionRule>,
}

/// 구매옵션 입력 규칙 — 쿠팡 카테고리 메타 API 기반 (프론트 옵션 편집기 힌트·검증용)
#[derive(Serialize)]
struct CoupangOptionRule {
    name: String,
    data_type: String,
    basic_unit: String,
    usable_units: Vec<String>,
    required: bool,
}

/// 상품명으로 쿠팡 노출 카테고리 자동추천 (categorization/predict API)
#[tauri::command]
async fn coupang_predict_category(
    state: State<'_, AppState>,
    account_id: i64,
    name: String,
) -> Result<String, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let creds_json: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '쿠팡'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "쿠팡 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&creds_json).unwrap_or_default()
    };
    let n = name.trim();
    if n.is_empty() {
        return Err("상품명을 먼저 입력하세요".into());
    }
    let code = markets::coupang::predict_category(&creds, n, "", "").await?;
    Ok(code.to_string())
}

/// 설정 페이지용: codex 설치 확인(없으면 자동 설치) + 로그인 확인(미로그인 시 브라우저 로그인 시작)
#[tauri::command]
async fn ai_setup() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| {
        ai::ensure_installed()?;
        match ai::status() {
            Ok(msg) => Ok(msg),
            Err(_) => {
                ai::login()?;
                Ok("codex 로그인이 필요합니다 — 브라우저에서 ChatGPT 로그인 후 다시 [설정 확인]을 눌러 주세요".to_string())
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 네이버 제한 태그 검사 — 입력 키워드 중 네이버에서 사용할 수 없는 것을 반환 (공백 제거 후 검사)
#[tauri::command]
async fn naver_check_keywords(
    state: State<'_, AppState>,
    account_id: i64,
    keywords: Vec<String>,
) -> Result<Vec<String>, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let creds_json: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '스마트스토어'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "스마트스토어 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&creds_json).unwrap_or_default()
    };
    let cleaned = markets::naver::sanitize_seller_tags(&keywords);
    markets::naver::check_restricted_tags(&creds, &cleaned).await
}

/// 쿠팡 카테고리별 정책(필수 구매옵션 명칭·필수 고시정보) 조회 — 옵션그룹 기본 세팅용
#[tauri::command]
async fn coupang_category_policy(
    state: State<'_, AppState>,
    account_id: i64,
    category_code: String,
) -> Result<CoupangCategoryPolicy, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let creds_json: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '쿠팡'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "쿠팡 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&creds_json).unwrap_or_default()
    };
    let category: i64 = category_code
        .trim()
        .parse()
        .map_err(|_| "쿠팡 노출 카테고리 코드(숫자)를 먼저 입력하세요".to_string())?;
    let policy = markets::coupang::category_policy(&creds, category).await?;
    Ok(CoupangCategoryPolicy {
        option_names: policy.option_names,
        notice_names: policy.notice_names,
        option_rules: policy
            .option_rules
            .into_iter()
            .map(|r| CoupangOptionRule {
                name: r.name,
                data_type: r.data_type,
                basic_unit: r.basic_unit,
                usable_units: r.usable_units,
                required: r.required,
            })
            .collect(),
    })
}

#[derive(Serialize)]
struct OriginArea {
    code: String,
    name: String,
}

/// 스마트스토어 원산지 코드 조회 — 이름/코드 부분일치 필터, 최대 80건
#[tauri::command]
async fn naver_origin_areas(
    state: State<'_, AppState>,
    account_id: i64,
    query: String,
) -> Result<Vec<OriginArea>, String> {
    let creds: HashMap<String, String> = {
        let db = lock_db(&state)?;
        let creds_json: String = db
            .query_row(
                "SELECT credentials FROM accounts WHERE id = ?1 AND market = '스마트스토어'",
                params![account_id],
                |r| r.get(0),
            )
            .map_err(|_| "스마트스토어 계정을 찾을 수 없습니다".to_string())?;
        serde_json::from_str(&creds_json).unwrap_or_default()
    };
    let q = query.trim().to_lowercase();
    let areas = markets::naver::fetch_origin_areas(&creds).await?;
    Ok(areas
        .into_iter()
        .filter(|(code, name)| {
            q.is_empty() || code.contains(&q) || name.to_lowercase().contains(&q)
        })
        .take(80)
        .map(|(code, name)| OriginArea { code, name })
        .collect())
}

/* ───────────────────────── 네이버 쇼핑베스트 수집 ───────────────────────── */

/// snxbest.naver.com/home 전체를 내부 브라우저로 긁어 로컬 저장
#[tauri::command]
async fn collect_best_keywords(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    inbox: State<'_, KwInbox>,
) -> Result<KeywordCollectSummary, String> {
    let label = "kw-best";
    let key = "snxbest::best";
    let key_json = serde_json::to_string(key).map_err(|e| e.to_string())?;
    let script = format!(
        r#"(function() {{
  function grab() {{
    var out = []; var seen = {{}};
    function push(t) {{
      t = (t || "").trim().replace(/\s+/g, " ");
      if (t.length < 2 || t.length > 40) return;
      if (/^[\d,\.]+$/.test(t)) return;
      if (/^[\d,\.]+원$/.test(t)) return;
      if (seen[t]) return; seen[t] = 1; out.push(t);
    }}
    var sels = [
      '[class*="keyword"]', '[class*="Keyword"]',
      '[class*="rank"] a', '[class*="Rank"] a',
      'ol li a', '[class*="chip"]', '[class*="tag"] a',
      '[class*="product"] [class*="title"]', '[class*="Product"] [class*="Title"]',
      'a[href*="query="]', 'a[href*="search.shopping"]'
    ];
    for (var i = 0; i < sels.length; i++) {{
      try {{
        document.querySelectorAll(sels[i]).forEach(function (el) {{ push(el.innerText); }});
      }} catch (e) {{}}
    }}
    return out.slice(0, 300);
  }}
  function send() {{
    try {{
      if (window.__TAURI__ && window.__TAURI__.core) {{
        window.__TAURI__.core.invoke('keyword_payload', {{ key: {key_json}, body: JSON.stringify(grab()) }});
      }}
    }} catch (e) {{}}
  }}
  if (document.readyState === 'complete') {{ setTimeout(send, 3500); }}
  else {{ window.addEventListener('load', function () {{ setTimeout(send, 3500); }}); }}
}})();"#,
        key_json = key_json
    );

    // 직전 수집 결과 제거
    if let Ok(mut m) = inbox.0.lock() {
        m.remove(key);
    }
    if let Some(w) = app.get_webview_window(label) {
        let _ = w.destroy();
    }

    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    {
        let app2 = app.clone();
        let script2 = script.clone();
        app.run_on_main_thread(move || {
            let res = (|| {
                let parsed = "https://snxbest.naver.com/home"
                    .parse::<tauri::Url>()
                    .map_err(|e| e.to_string())?;
                tauri::WebviewWindowBuilder::new(&app2, "kw-best", tauri::WebviewUrl::External(parsed))
                    .title("네이버 쇼핑베스트 수집")
                    .inner_size(1100.0, 800.0)
                    .visible(false)
                    .initialization_script(&script2)
                    .build()
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })();
            let _ = tx.send(res);
        })
        .map_err(|e| e.to_string())?;
    }
    rx.recv().map_err(|e| e.to_string())??;

    // 렌더링+스크랩 대기 (최대 30초)
    let arc = inbox.0.clone();
    let key2 = key.to_string();
    let body = tauri::async_runtime::spawn_blocking(move || {
        for _ in 0..100 {
            if let Ok(m) = arc.lock() {
                if let Some(v) = m.get(&key2) {
                    return Some(v.clone());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        None
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(w) = app.get_webview_window(label) {
        let _ = w.destroy();
    }

    let body = body.ok_or("쇼핑베스트 페이지 응답 시간 초과 (네트워크 확인)")?;
    let raw: Vec<String> = serde_json::from_str(&body).unwrap_or_default();

    const BLACKLIST: [&str; 28] = [
        "로그인", "회원가입", "전체보기", "더보기", "바로가기", "이전", "다음", "닫기",
        "검색", "장바구니", "마이페이지", "알림", "홈", "쇼핑홈", "베스트", "이벤트",
        "쿠폰", "고객센터", "공지사항", "네이버", "NAVER", "쇼핑MY", "찜", "리뷰",
        "광고", "원쁠딜", "선물하기", "해외직구",
    ];
    let keywords: Vec<String> = raw
        .into_iter()
        .filter(|k| !BLACKLIST.contains(&k.as_str()))
        .filter(|k| !k.contains("배송") || k.chars().count() > 6)
        .collect();
    if keywords.is_empty() {
        return Err("쇼핑베스트에서 키워드를 찾지 못했습니다 (페이지 구조 변경 가능)".into());
    }

    let found = keywords.len();
    let mut added = 0usize;
    {
        let db = lock_db(&state)?;
        for (idx, k) in keywords.iter().enumerate() {
            let n = db
                .execute(
                    "INSERT INTO keywords (seed, keyword, source, rank) VALUES ('쇼핑베스트', ?1, 'snxbest', ?2)
                     ON CONFLICT(seed, keyword, source) DO UPDATE SET rank = excluded.rank",
                    params![k, (idx + 1) as i64],
                )
                .map_err(|e| e.to_string())?;
            added += n;
        }
    }
    Ok(KeywordCollectSummary { added, found })
}

/* ───────────────────────── AI (Codex) ───────────────────────── */

#[tauri::command]
async fn ai_status() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(ai::status)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn ai_login() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(ai::login)
        .await
        .map_err(|e| e.to_string())?
}

/// 상품 상세페이지 HTML을 AI로 생성해 반환 (저장은 사용자가 검토 후 직접)
#[tauri::command]
async fn ai_generate_detail(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    product_id: i64,
) -> Result<String, String> {
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let (name, price, market) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT p.name, p.price, a.market
             FROM products p JOIN accounts a ON a.id = p.account_id
             WHERE p.id = ?1",
            params![product_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
        )
        .map_err(|_| "상품을 찾을 수 없습니다".to_string())?
    };
    tauri::async_runtime::spawn_blocking(move || {
        ai::generate_detail_html(&name, price, &market, &ai_model, &ai_effort)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 크롤러가 보낸 상품 페이지 HTML을 코덱스로 파싱해 제목·옵션·상세를 뽑는다.
/// 상세가 이미지로만 된 페이지에서 텍스트 수집이 비었을 때 보완용으로 호출한다.
#[tauri::command]
async fn ai_parse_product_html(
    app: tauri::AppHandle,
    page_html: String,
    hint_title: String,
) -> Result<serde_json::Value, String> {
    if page_html.trim().is_empty() {
        return Err("파싱할 페이지 HTML이 없습니다".into());
    }
    let settings = load_settings(&app);
    let (model, effort) = (settings.ai_model.clone(), settings.ai_effort.clone());
    tauri::async_runtime::spawn_blocking(move || {
        ai::parse_product_html(&page_html, &hint_title, &model, &effort)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 원본상품 상세페이지 HTML을 AI로 생성해 반환 (저장은 사용자가 검토 후 직접)
#[tauri::command]
async fn ai_generate_master_detail(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    master_id: i64,
) -> Result<String, String> {
    let (ai_model, ai_effort) = {
        let s = load_settings(&app);
        (s.ai_model, s.ai_effort)
    };
    let (name, registration_raw, local_images_raw, detail_images_raw, image_url_raw, options_raw) = {
        let db = lock_db(&state)?;
        db.query_row(
            "SELECT name, registration, local_images, detail_images, image_url, options
             FROM master_products WHERE id = ?1",
            params![master_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .map_err(|_| "원본 상품을 찾을 수 없습니다".to_string())?
    };
    let registration = parse_registration(&registration_raw);
    let product_details = registration
        .get("source_product_details")
        .filter(|value| value.is_object())
        .and_then(|value| serde_json::to_string_pretty(value).ok())
        .unwrap_or_default();
    // 카테고리 이름 — 설정된 마켓 카테고리 코드의 전체 경로명 (없으면 codex가 사진·상품명으로 판단)
    let category: String = {
        let db = lock_db(&state)?;
        let ncode = registration_string(&registration, "naver_category_id");
        let ccode = registration_string(&registration, "coupang_category_code");
        let mut cat = String::new();
        if !ncode.is_empty() {
            cat = db
                .query_row(
                    "SELECT full_name FROM market_categories WHERE market='스마트스토어' AND code=?1",
                    params![ncode],
                    |r| r.get(0),
                )
                .unwrap_or_default();
        }
        if cat.is_empty() && !ccode.is_empty() {
            cat = db
                .query_row(
                    "SELECT full_name FROM market_categories WHERE market='쿠팡' AND code=?1",
                    params![ccode],
                    |r| r.get(0),
                )
                .unwrap_or_default();
        }
        cat
    };
    // 소재 이미지 — 보관함(상세→썸네일 순) 우선, 없으면 대표 이미지 URL 다운로드
    let dir = image_dir(&app)?;
    let local_images: Vec<String> = serde_json::from_str(&local_images_raw).unwrap_or_default();
    let detail_images: Vec<String> = serde_json::from_str(&detail_images_raw).unwrap_or_default();
    let mut materials: Vec<std::path::PathBuf> = detail_images
        .iter()
        .chain(local_images.iter())
        .map(|n| dir.join(n))
        .filter(|p| p.parent() == Some(dir.as_path()) && p.is_file())
        .collect();
    // 수집 원본 상세·썸네일(원격)도 내려받아 소재로 혼합
    if materials.len() < 8 {
        let mut remote: Vec<String> = registration_list(&registration, "source_detail_images", 8);
        remote.extend(registration_list(&registration, "additional_images", 8));
        if image_url_raw.starts_with("http") {
            remote.push(image_url_raw.clone());
        }
        remote.dedup();
        for u in remote {
            if materials.len() >= 8 {
                break;
            }
            if !u.starts_with("http") {
                continue;
            }
            if let Ok(n) = download_image_to_library(&app, &state, &u).await {
                let p = dir.join(n);
                if p.is_file() && !materials.contains(&p) {
                    materials.push(p);
                }
            }
        }
    }
    let src_path = match materials.first().cloned() {
        Some(p) => p,
        None => return Err("상세를 만들 소재 이미지가 없습니다 — 대표 이미지를 먼저 등록해 주세요".into()),
    };
    let extra: Vec<std::path::PathBuf> = materials.into_iter().skip(1).collect();
    // 판매 옵션 — 그룹·값 요약과 값별 스와치 사진을 소재로 제공해 라인업 섹션을 만들 수 있게 한다
    let options_value = parse_options(&options_raw);
    let side = if options_value["naver"]["groups"].as_array().map_or(false, |a| !a.is_empty()) {
        "naver"
    } else {
        "coupang"
    };
    let mut options_desc = String::new();
    let mut option_images: Vec<(String, std::path::PathBuf)> = Vec::new();
    if let Some(groups) = options_value[side]["groups"].as_array() {
        for g in groups {
            let title = g["title"].as_str().unwrap_or("옵션");
            let Some(arr) = g["items"].as_array() else { continue };
            let values: Vec<&str> = arr.iter().filter_map(|i| i["value"].as_str()).collect();
            if values.is_empty() {
                continue;
            }
            let shown = values.iter().take(20).cloned().collect::<Vec<_>>().join(", ");
            let more = if values.len() > 20 { " 외" } else { "" };
            options_desc.push_str(&format!("- {}: {}{} (총 {}종)\n", title, shown, more, values.len()));
            for it in arr {
                if option_images.len() >= 10 {
                    break;
                }
                let value = it["value"].as_str().unwrap_or("");
                let url = it["image"].as_str().unwrap_or("");
                if value.is_empty() || !url.starts_with("http") {
                    continue;
                }
                if let Ok(n) = download_image_to_library(&app, &state, url).await {
                    let p = dir.join(n);
                    if p.is_file() {
                        option_images.push((value.to_string(), p));
                    }
                }
            }
        }
    }
    // codex 자유 생성 — 상품명·카테고리만 주고 이미지 구성부터 HTML까지 전부 맡긴다
    let sp = src_path.to_string_lossy().to_string();
    let nm = name.clone();
    let ct = category.clone();
    let pd = product_details.clone();
    let m2 = ai_model.clone();
    let e2 = ai_effort.clone();
    let (mut html, images) = tauri::async_runtime::spawn_blocking(move || {
        ai::ensure_installed()?;
        ai::generate_detail_freeform(&sp, &extra, &nm, &ct, &options_desc, &option_images, &pd, &m2, &e2)
    })
    .await
    .map_err(|e| e.to_string())??;
    // 생성 이미지를 보관함 저장 → R2 발행 → HTML의 파일명 참조를 공개 URL로 치환
    for (fname, p) in images {
        let Ok(bytes) = std::fs::read(&p) else { continue };
        let lib_name = format!("free_{}_{}", master_id, fname);
        if let Ok(saved) = save_image_to_library(&app, &state, &lib_name, bytes).await {
            if let Ok(u) = publish_local_image(&app, &state, &saved).await {
                html = html.replace(&format!("src=\"{}\"", fname), &format!("src=\"{}\"", u));
                html = html.replace(&format!("src='{}'", fname), &format!("src=\"{}\"", u));
            }
        }
    }
    Ok(html)
}

/* ───────────────────────── 엔트리 ───────────────────────── */

#[cfg(test)]
mod category_link_tests {
    use super::*;

    fn rows() -> Vec<CatRow> {
        vec![
            ("64390".into(), "방진마스크".into(), "생활용품>안전용품>산업안전용품/장갑>방진마스크".into()),
            ("70690".into(), "마스크".into(), "패션의류잡화>남녀공용잡화>공용 패션마스크/스트랩>마스크".into()),
            ("104169".into(), "선물용 텀블러/콜드컵".into(), "주방용품>수저/컵/식기>컵/머그/잔>텀블러>선물용 텀블러/콜드컵".into()),
            ("1234".into(), "의류관리기".into(), "가전/디지털>생활가전>세탁기/건조기>의류관리기".into()),
        ]
    }

    #[test]
    fn semantic_match_prefers_context_over_exact_name() {
        let rows = rows();
        let idx = build_cat_index(&rows);
        // 공구>안전용품>마스크: 이름이 정확히 같은 "패션 마스크"보다
        // 맥락(안전용품)이 겹치는 "방진마스크"를 골라야 한다
        let m = best_semantic_match("마스크", "생활/건강>공구>안전용품>마스크", &idx, 0.2).unwrap();
        assert_eq!(m.0, "64390", "맥락 우선이어야 하는데 {} 선택됨", m.2);
    }

    #[test]
    fn semantic_match_finds_variant_names() {
        let rows = rows();
        let idx = build_cat_index(&rows);
        // 표기 변형: "세탁/건조기" vs "세탁기/건조기" 경로도 바이그램으로 연결
        let m = best_semantic_match("의류관리기", "디지털/가전>생활가전>세탁/건조기>의류관리기", &idx, 0.2).unwrap();
        assert_eq!(m.0, "1234");
        // 텀블러: 리프명이 부분적으로만 겹쳐도 연결
        let m2 = best_semantic_match("텀블러", "생활/건강>주방용품>잔/컵>텀블러", &idx, 0.2).unwrap();
        assert_eq!(m2.0, "104169");
    }

    #[test]
    fn semantic_match_rejects_unrelated() {
        let rows = rows();
        let idx = build_cat_index(&rows);
        assert!(best_semantic_match("강아지사료", "생활/건강>반려동물>강아지사료", &idx, 0.2).is_none());
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;

    fn listing() -> markets::NewListing {
        markets::NewListing {
            name: "공통 상품명".into(),
            sku: "SKU-1".into(),
            price: 10_000,
            stock: 3,
            image_url: "https://example.com/main.jpg".into(),
            detail_html: "<p>상세</p>".into(),
            brand: "브랜드".into(),
            manufacturer: "제조사".into(),
            keywords: vec![],
            additional_images: vec![],
            option_groups: vec![],
            option_combos: vec![],
            sale_price: 0,
        }
    }

    #[test]
    fn registration_list_accepts_lines_and_commas() {
        let profile = serde_json::json!({ "keywords": "첫째, 둘째\n셋째" });
        assert_eq!(
            registration_list(&profile, "keywords", 20),
            vec!["첫째", "둘째", "셋째"]
        );
    }

    #[test]
    fn market_profile_overrides_listing_and_credentials() {
        let profile = serde_json::json!({
            "coupang_name": "쿠팡 전용 상품명",
            "coupang_price": "12900",
            "coupang_category_code": "123456",
            "delivery_charge": "3000"
        });
        let mut item = listing();
        let mut creds = HashMap::new();
        apply_registration_profile(&mut item, "쿠팡", &mut creds, &profile);
        assert_eq!(item.name, "쿠팡 전용 상품명");
        assert_eq!(item.price, 12_900);
        assert_eq!(creds.get("display_category_code").map(String::as_str), Some("123456"));
        assert_eq!(creds.get("delivery_charge").map(String::as_str), Some("3000"));
    }

    #[test]
    fn market_sale_price_applies_only_when_lower() {
        let profile = serde_json::json!({ "naver_sale_price": "8000" });
        let mut item = listing();
        let mut creds = HashMap::new();
        apply_registration_profile(&mut item, "스마트스토어", &mut creds, &profile);
        assert_eq!(item.sale_price, 8_000);

        // 판매가 이상이면 무시
        let profile = serde_json::json!({ "coupang_sale_price": "20000" });
        let mut item = listing();
        apply_registration_profile(&mut item, "쿠팡", &mut creds, &profile);
        assert_eq!(item.sale_price, 0);
    }

    #[test]
    fn options_are_per_market() {
        let raw = r#"{"naver":{"groups":[{"title":"색상","items":[{"value":"빨강","price":0,"stock":5}]}]},
                       "coupang":{"groups":[{"title":"타입","items":[{"value":"A형","price":100,"stock":3},{"value":"B형","price":200,"stock":2}]}]}}"#;
        let v = parse_options(raw);
        let n = options_to_listing(&v, "스마트스토어");
        let c = options_to_listing(&v, "쿠팡");
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].title, "색상");
        assert_eq!(n[0].items.len(), 1);
        assert_eq!(c[0].title, "타입");
        assert_eq!(c[0].items.len(), 2);
    }

    #[test]
    fn legacy_options_copied_to_both_markets() {
        let raw = r#"{"groups":[{"title":"사이즈","items":[{"value":"L","price":0,"stock":1}]}]}"#;
        let v = parse_options(raw);
        assert_eq!(v["naver"]["groups"][0]["title"], "사이즈");
        assert_eq!(v["coupang"]["groups"][0]["title"], "사이즈");
    }

    #[test]
    fn collected_options_merge_only_source_market() {
        let current = r#"{"naver":{"groups":[{"title":"네이버색상","items":[{"value":"빨강"}]}],"combos":[]},"coupang":{"groups":[{"title":"기존쿠팡","items":[{"value":"A"}]}],"combos":[]}}"#;
        let incoming = r#"{"naver":{"groups":[{"title":"수집색상","items":[{"value":"파랑"}]}],"combos":[]},"coupang":{"groups":[{"title":"수집쿠팡","items":[{"value":"B"}]}],"combos":[]}}"#;
        let merged = parse_options(&merge_market_options(current, incoming, "쿠팡", false));
        assert_eq!(merged["naver"]["groups"][0]["title"], "네이버색상");
        assert_eq!(merged["coupang"]["groups"][0]["title"], "수집쿠팡");
    }

    #[test]
    fn collected_options_fill_empty_opposite_market() {
        let current = r#"{"naver":{"groups":[],"combos":[]},"coupang":{"groups":[],"combos":[]}}"#;
        let incoming = r#"{"naver":{"groups":[{"title":"색상","items":[{"value":"빨강"}]}],"combos":[{"values":["빨강"],"sku":"R","price":0,"stock":3}]},"coupang":{"groups":[{"title":"색상","items":[{"value":"빨강"}]}],"combos":[{"values":["빨강"],"sku":"R","price":0,"stock":3}]}}"#;
        let merged = parse_options(&merge_market_options(current, incoming, "스마트스토어", true));
        assert_eq!(merged["naver"]["groups"][0]["title"], "색상");
        assert_eq!(merged["coupang"]["groups"][0]["title"], "색상");
        assert_eq!(merged["coupang"]["combos"][0]["sku"], "R");
    }


    #[test]
    fn cross_market_defaults_fill_names_prices_and_keywords() {
        let mut registration = serde_json::json!({"coupang_keywords":"소파,의자"});
        fill_cross_market_defaults(&mut registration, "쿠팡", "테스트 소파", 39000);
        assert_eq!(registration["naver_name"], "테스트 소파");
        assert_eq!(registration["coupang_name"], "테스트 소파");
        assert_eq!(registration["naver_price"], "39000");
        assert_eq!(registration["coupang_price"], "39000");
        assert_eq!(registration["naver_keywords"], "소파,의자");
    }

    #[test]
    fn market_prices_follow_master_when_unset_or_same() {
        // 비어 있거나 이전 원본가와 같은 마켓 가격은 새 원본가를 따라간다
        let reg = r#"{"naver_price":"10000","coupang_price":"10000"}"#;
        let out = sync_market_prices_with_master(reg, 10000, 12000);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["naver_price"], "12000");
        assert_eq!(v["coupang_price"], "12000");

        let reg2 = r#"{}"#;
        let out2 = sync_market_prices_with_master(reg2, 10000, 12000);
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["naver_price"], "12000");
        assert_eq!(v2["coupang_price"], "12000");
    }

    #[test]
    fn market_prices_keep_explicit_different_value() {
        // 마켓 가격을 직접 다르게 정한 경우 그 값을 유지한다
        let reg = r#"{"naver_price":"9900","coupang_price":"10000"}"#;
        let out = sync_market_prices_with_master(reg, 10000, 12000);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["naver_price"], "9900");
        assert_eq!(v["coupang_price"], "12000");
    }

    #[test]
    fn market_prices_untouched_when_master_price_same() {
        let reg = r#"{"naver_price":"9900"}"#;
        let out = sync_market_prices_with_master(reg, 12000, 12000);
        assert_eq!(out, reg);
    }


    #[test]
    fn category_link_fills_only_missing_side() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE category_links (naver_code TEXT, coupang_code TEXT);
                          INSERT INTO category_links VALUES ('500001', '12345');").unwrap();
        let mut from_naver = serde_json::json!({"naver_category_id":"500001"});
        fill_linked_categories(&db, &mut from_naver);
        assert_eq!(from_naver["coupang_category_code"], "12345");
        let mut both = serde_json::json!({"naver_category_id":"500001","coupang_category_code":"99999"});
        fill_linked_categories(&db, &mut both);
        assert_eq!(both["coupang_category_code"], "99999");
    }


    #[test]
    fn combos_override_derived_combinations() {
        let raw = r#"{"naver":{"groups":[{"title":"색상","items":[{"value":"빨강"},{"value":"파랑"}]},
                                          {"title":"사이즈","items":[{"value":"L"}]}],
                                "combos":[{"values":["빨강","L"],"sku":"T-RED-L","price":-500,"stock":7,"image":"https://img/red-l.jpg"},
                                          {"values":["파랑","L"],"sku":"T-BLUE-L","price":1000,"stock":2,"image":""}]}}"#;
        let v = parse_options(raw);
        let mut item = listing();
        item.option_groups = options_to_listing(&v, "스마트스토어");
        item.option_combos = options_to_combos(&v, "스마트스토어");
        let combos = item.option_combinations();
        assert_eq!(combos.len(), 2);
        assert_eq!(combos[0].values, vec!["빨강", "L"]);
        assert_eq!(combos[0].sku, "T-RED-L");
        assert_eq!(combos[0].extra_price, -500); // 추가금 음수 허용
        assert_eq!(combos[0].stock, 7);
        assert_eq!(combos[0].image_url, "https://img/red-l.jpg");
        assert_eq!(combos[1].sku, "T-BLUE-L");

        // combos가 없으면 기존처럼 그룹에서 파생
        item.option_combos = vec![];
        let derived = item.option_combinations();
        assert_eq!(derived.len(), 2);
        assert!(derived[0].sku.is_empty());
    }

    /// UT-P0-012 (REG-007): 할인가는 판매가보다 작을 때만 적용되고,
    /// 같거나 크거나 0 이하면 무시해 음수·역전 판매가가 생기지 않는다.
    #[test]
    fn sale_price_boundaries_never_produce_an_invalid_discount() {
        let mut creds = HashMap::new();
        let apply = |sale: &str, creds: &mut HashMap<String, String>| {
            let profile = serde_json::json!({ "naver_sale_price": sale });
            let mut item = listing(); // price = 10_000
            apply_registration_profile(&mut item, "스마트스토어", creds, &profile);
            item.sale_price
        };
        assert_eq!(item_price(), 10_000, "기준 판매가 확인");

        // 유효: 판매가 미만
        assert_eq!(apply("9990", &mut creds), 9_990);
        assert_eq!(apply("10", &mut creds), 10);
        // 무효: 같음·초과·0·음수·비수치
        for sale in ["10000", "10010", "0", "-1", "-5000", "abc", ""] {
            assert_eq!(
                apply(sale, &mut creds),
                0,
                "할인가 {sale:?}는 적용되지 않아야 한다"
            );
        }

        // 마켓 가격을 함께 올리면 그 가격 기준으로 다시 판정한다
        let profile = serde_json::json!({ "naver_price": "30000", "naver_sale_price": "20000" });
        let mut item = listing();
        apply_registration_profile(&mut item, "스마트스토어", &mut creds, &profile);
        assert_eq!(item.price, 30_000);
        assert_eq!(item.sale_price, 20_000);
    }

    fn item_price() -> i64 {
        listing().price
    }

    /// UT-P0-013 (MST-003, MST-005): 한 마켓의 프로필·옵션 값이 반대 마켓 값을 바꾸지 않는다.
    #[test]
    fn saving_one_market_profile_never_touches_the_other_market() {
        // 두 마켓에 서로 다른 이름·가격·할인가·카테고리가 저장된 원본
        let profile = serde_json::json!({
            "naver_name": "스토어용 이름",
            "naver_price": "22000",
            "naver_sale_price": "19000",
            "naver_category_id": "50000001",
            "coupang_name": "쿠팡용 이름",
            "coupang_price": "24000",
            "coupang_sale_price": "21000",
            "coupang_category_code": "80000002",
            "coupang_display_name": "쿠팡 노출명",
        });

        let mut naver_creds = HashMap::new();
        let mut naver_item = listing();
        apply_registration_profile(
            &mut naver_item,
            "스마트스토어",
            &mut naver_creds,
            &profile,
        );
        let mut coupang_creds = HashMap::new();
        let mut coupang_item = listing();
        apply_registration_profile(&mut coupang_item, "쿠팡", &mut coupang_creds, &profile);

        // 각 마켓은 자기 값만 읽는다
        assert_eq!(naver_item.name, "스토어용 이름");
        assert_eq!(naver_item.price, 22_000);
        assert_eq!(naver_item.sale_price, 19_000);
        assert_eq!(naver_creds.get("category_id").map(String::as_str), Some("50000001"));
        assert!(naver_creds.get("display_category_code").is_none());
        assert!(naver_creds.get("coupang_display_name").is_none());

        assert_eq!(coupang_item.name, "쿠팡용 이름");
        assert_eq!(coupang_item.price, 24_000);
        assert_eq!(coupang_item.sale_price, 21_000);
        assert_eq!(
            coupang_creds.get("display_category_code").map(String::as_str),
            Some("80000002")
        );
        assert_eq!(
            coupang_creds.get("coupang_display_name").map(String::as_str),
            Some("쿠팡 노출명")
        );
        assert!(coupang_creds.get("category_id").is_none());

        // 한쪽 마켓 화면에서 저장(부분 payload)해도 반대 마켓 값은 남는다
        let saved = merge_registration(
            &profile.to_string(),
            r#"{"coupang_name":"쿠팡 새이름","coupang_price":"25000"}"#,
        );
        assert_eq!(saved["coupang_name"], "쿠팡 새이름");
        assert_eq!(saved["coupang_price"], "25000");
        assert_eq!(saved["naver_name"], "스토어용 이름");
        assert_eq!(saved["naver_price"], "22000");
        assert_eq!(saved["naver_sale_price"], "19000");
        assert_eq!(saved["naver_category_id"], "50000001");

        // 옵션도 마켓별로 분리된다 — 한쪽 편집이 반대쪽 조합을 바꾸지 않는다
        let raw = r#"{"naver":{"groups":[{"title":"색상","items":[{"value":"빨강","price":0,"stock":5}]}]},
                       "coupang":{"groups":[{"title":"용량","items":[{"value":"1L","price":500,"stock":2}]}]}}"#;
        let options = parse_options(raw);
        let naver_groups = options_to_listing(&options, "스마트스토어");
        let coupang_groups = options_to_listing(&options, "쿠팡");
        assert_eq!(naver_groups[0].title, "색상");
        assert_eq!(coupang_groups[0].title, "용량");
        assert_eq!(naver_groups[0].items[0].value, "빨강");
        assert_eq!(coupang_groups[0].items[0].value, "1L");
    }
}



#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build());
    // MCP 브리지 — 디버그 빌드에서만 등록 (Claude가 실제 앱을 직접 조작·검증). 릴리즈엔 미포함.
    // 기본 포트 9223은 다른 프로젝트 앱(octo-ui 등)이 쓰므로 9250대로 분리, 로컬 전용 바인딩.
    #[cfg(debug_assertions)]
    let builder = builder.plugin(
        tauri_plugin_mcp_bridge::Builder::new()
            .bind_address("127.0.0.1")
            .base_port(9250)
            .build(),
    );
    builder
        .setup(|app| {
            #[cfg(not(debug_assertions))]
            {
                let update_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    match update_handle.updater() {
                        Ok(updater) => match updater.check().await {
                            Ok(Some(update)) => {
                                eprintln!("[updater] 새 버전 {} 다운로드 시작", update.version);
                                match update.download_and_install(|_, _| {}, || {}).await {
                                    Ok(()) => {
                                        eprintln!("[updater] 설치 완료 — 앱을 재시작합니다");
                                        update_handle.restart();
                                    }
                                    Err(error) => eprintln!("[updater] 다운로드 또는 설치 실패: {}", error),
                                }
                            }
                            Ok(None) => eprintln!("[updater] 최신 버전 사용 중"),
                            Err(error) => eprintln!("[updater] 업데이트 확인 실패: {}", error),
                        },
                        Err(error) => eprintln!("[updater] 초기화 실패: {}", error),
                    }
                });
            }

            // codex 실행 로그를 웹뷰 터미널 모달로 중계 — ai.rs의 스트리밍 러너가 라인마다 호출한다
            {
                let handle = app.handle().clone();
                let _ = ai::CODEX_LOG_SINK.set(Box::new(move |label: &str, line: &str| {
                    let _ = handle.emit(
                        "codex-log",
                        serde_json::json!({ "label": label, "line": line }),
                    );
                }));
            }
            let dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."));
            // 설정에 DB 경로가 있으면 그 경로를 사용 (설정 변경은 재시작 후 적용)
            let settings = load_settings(app.handle());
            let db_file = if settings.db_path.trim().is_empty() {
                dir.join("smartku.db")
            } else {
                std::path::PathBuf::from(settings.db_path.trim())
            };
            // Cloudflare/R2는 선택 설정이다. 미구성 상태에서는 외부 명령이나 로그인을
            // 시도하지 않고 로컬 DB로 시작하며, 사용자가 설정 화면에서 직접 구성한다.
            let mut settings = settings;

            // 원격 동기화 모드에서도 주문 개인정보는 로컬 DB에만 영속 저장한다.
            // R2의 db-live/에는 orders 행을 제거하고 VACUUM한 안전 스냅샷만 저장한다.
            let cf_boot = settings.cloudflare.clone();
            let remote_bucket = if cf_boot.db_bucket.trim().is_empty() {
                cf_boot.image_bucket.clone()
            } else {
                cf_boot.db_bucket.clone()
            };
            let remote_mode =
                cf_boot.remote_db && cf_boot.ready() && !remote_bucket.trim().is_empty();
            let remote_attempt = if remote_mode {
                Some((|| -> Result<Connection, std::io::Error> {
                    let cf2 = cf_boot.clone();
                    let bucket2 = remote_bucket.clone();
                    let fetched = tauri::async_runtime::block_on(async move {
                        match tokio::time::timeout(
                            std::time::Duration::from_secs(8),
                            cloudflare::r2_get(&cf2, &bucket2, cloudflare::KEY_DB_LIVE),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err("원격 DB 시작 연결 제한 시간(8초) 초과".to_string()),
                        }
                    });
                    let conn = match fetched {
                    Ok(Some((bytes, _))) => {
                        // 자격증명 보호: 원격 접속 실패로 로컬 폴백 세션에서 마켓 키를 입력한 경우,
                        // 로컬 파일의 키가 원격 스냅샷보다 많으면 로컬을 시드로 사용해 원격을 갱신한다.
                        // 11번가는 지원 종료로 정리 대상이라 비교에서 제외 — 옛 파일이 11번가 계정 수로 이겨서
                        // 매 시작마다 원격 최신을 덮는 루프를 막는다 (2026-07-13 실제 데이터 유실 사고)
                        let creds_in = |path: &std::path::Path| -> i64 {
                            Connection::open(path)
                                .ok()
                                .map(|c| count_market_credentials(&c))
                                .unwrap_or(0)
                        };
                        let tmp_remote = std::env::temp_dir().join("dta_boot_remote.db");
                        let _ = std::fs::write(&tmp_remote, &bytes);
                        let remote_creds = creds_in(&tmp_remote);
                        let local_creds = if db_file.is_file() { creds_in(&db_file) } else { 0 };
                        // 원격 스냅샷의 스키마 리비전 — 구버전 앱이 새 스키마 원격을 만지지 않게 한다
                        let remote_rev: i64 = Connection::open(&tmp_remote)
                            .ok()
                            .and_then(|c| {
                                c.query_row("PRAGMA user_version", [], |r| r.get(0)).ok()
                            })
                            .unwrap_or(0);
                        let mut mem = db::open(&db_file)
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                        match boot_apply_decision(
                            remote_rev,
                            db::SCHEMA_REVISION,
                            local_creds,
                            remote_creds,
                        ) {
                            BootApply::KeepLocalNewerRemoteSchema => eprintln!(
                                "[remote-db] 원격 스키마 리비전({}) > 이 앱({}) — 원격을 적용하지 않고 로컬을 유지합니다. 앱을 업데이트하세요.",
                                remote_rev,
                                db::SCHEMA_REVISION
                            ),
                            BootApply::KeepLocalMoreCredentials => eprintln!(
                                "[remote-db] 로컬 DB의 마켓 자격증명이 더 많음({} > {}) — 로컬을 유지하고 곧 안전 스냅샷을 갱신합니다",
                                local_creds, remote_creds
                            ),
                            BootApply::ApplyRemote => {
                                // 원격 적용 전 로컬 사본 — remote-wins가 마지막 업로드 이후의
                                // 로컬 변경을 덮기 전에 복구 지점을 남긴다 (backups/, 최근 8개)
                                db::backup_db_file(&db_file, "pre-remote");
                                stash_local_orders(&mem)
                                    .and_then(|_| restore_into(&mut mem, &bytes))
                                    .and_then(|_| db::init_schema(&mem))
                                    .and_then(|_| restore_stashed_orders(&mem))
                                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                                eprintln!("[remote-db] 원격 DB 로드 완료 ({} KB) — 주문은 로컬 보존, 이전 로컬은 backups/에 백업", bytes.len() / 1024);
                            }
                        }
                        let _ = std::fs::remove_file(&tmp_remote);
                        mem
                    }
                    Ok(None) => {
                        let mem = db::open(&db_file)
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
                        eprintln!("[remote-db] 원격이 비어 있어 기존 로컬 DB를 시드로 사용 — 주문을 제외한 안전 스냅샷을 곧 업로드합니다");
                        mem
                    }
                        Err(e) => {
                            return Err(std::io::Error::new(std::io::ErrorKind::Other, e));
                        }
                    };
                    Ok(conn)
                })()
                .map_err(|e| e.to_string()))
            } else {
                None
            };
            let default_db_file = dir.join("smartku.db");
            let (conn, remote_active) = choose_boot_connection(
                remote_attempt,
                &db_file,
                &default_db_file,
            )
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            // 부팅 자가 복구 — 손상된 UTF-8/JSON 셀을 정상값으로 되돌려 상품조회가 절대 안 깨지게 한다.
            match repair_db_conn(&conn) {
                Ok(r) => {
                    if r.get("repaired_cells").and_then(|v| v.as_i64()).unwrap_or(0) > 0 {
                        eprintln!("[repair] 부팅 자가 복구: {}", r);
                    }
                }
                Err(e) => eprintln!("[repair] 부팅 복구 실패(무시하고 계속): {}", e),
            }
            app.manage(AppState { db: Mutex::new(conn) });
            app.manage(RemoteSync {
                active: std::sync::atomic::AtomicBool::new(remote_active),
                editor: std::sync::atomic::AtomicBool::new(true),
                holder: std::sync::Mutex::new(String::new()),
            });
            app.manage(KwInbox::default());
            if settings.browser_bridge_token.trim().is_empty() {
                settings.browser_bridge_token = browser_bridge::BrowserBridge::generate_token();
                store_settings(app.handle(), &settings)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
            }
            app.manage(browser_bridge::BrowserBridge::new(
                settings.browser_bridge_token.clone(),
            ));
            browser_bridge::start(app.handle().clone());

            // 최초 1회: 기존 로컬 데이터(보관함 이미지·상세이미지)를 서버로 자동 이전
            if remote_active && !settings.migrated_to_remote {
                let mh = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    let _ = mh.emit("remote-status", "🚚 기존 데이터를 서버로 이전하는 중… (이미지·상세이미지·DB)");
                    match migrate_all_to_remote(mh.clone(), mh.state()).await {
                        Ok(msg) => {
                            let _ = mh.emit("remote-status", msg);
                        }
                        Err(e) => {
                            let _ = mh.emit("remote-status", format!("⚠ 서버 이전 실패 (설정에서 🚚 버튼으로 재시도): {}", e));
                        }
                    }
                });
            }

            // 매일 첫 시작 시 개인 DB 자동 백업 — db/backups/sku-daily-YYYYMMDD.db (같은 날은 1개 유지).
            // 동기화 사고(옛 스냅샷이 원격을 덮는 등)에서 하루 단위 복구 지점을 확보한다.
            if remote_active {
                let bh = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(25)).await;
                    let cf = load_settings(&bh).cloudflare;
                    if !cf.ready() {
                        return;
                    }
                    let bucket = if cf.db_bucket.trim().is_empty() {
                        cf.image_bucket.clone()
                    } else {
                        cf.db_bucket.clone()
                    };
                    if bucket.trim().is_empty() {
                        return;
                    }
                    let key = daily_backup_key(chrono::Local::now().date_naive());
                    if let Ok(Some(_)) = cloudflare::r2_head(&cf, &bucket, &key).await {
                        return; // 오늘 백업이 이미 있음
                    }
                    let tmp = std::env::temp_dir().join("dta_daily_backup.db");
                    {
                        let state = bh.state::<AppState>();
                        let db = match state.db.lock() {
                            Ok(d) => d,
                            Err(_) => return,
                        };
                        let _ = std::fs::remove_file(&tmp);
                        let sql = format!(
                            "VACUUM INTO '{}'",
                            tmp.display().to_string().replace('\'', "''")
                        );
                        if db.execute_batch(&sql).is_err() {
                            return;
                        }
                    }
                    if let Ok(bytes) = std::fs::read(&tmp) {
                        match cloudflare::r2_put(&cf, &bucket, &key, bytes, "application/octet-stream").await {
                            Ok(()) => {
                                eprintln!("[remote-db] 일일 자동 백업 완료: {}", key);
                                // 보관 정책: 최근 7일만 유지 — 날짜 키라 목록 조회 없이 지난 키를 직접 삭제.
                                // 8~15일 전 구간을 지워 하루 한 번씩 밀린 백업도 따라잡는다 (R2 무료 한도 보호).
                                for old_key in expired_backup_keys(chrono::Local::now().date_naive()) {
                                    if let Err(e) = cloudflare::r2_delete(&cf, &bucket, &old_key).await {
                                        eprintln!("[remote-db] 옛 백업 정리 실패({}): {}", old_key, e);
                                    }
                                }
                                eprintln!("[remote-db] 백업 보관 정리 완료 — 최근 7일 유지");
                            }
                            Err(e) => eprintln!("[remote-db] 일일 백업 실패: {}", e),
                        }
                    }
                    let _ = std::fs::remove_file(&tmp);
                });
            }

            // D1 버전 원장 준비 — R2(저장) + D1(세대 조정). 실패해도 기존 해시/HEAD 방식으로 폴백.
            if remote_active {
                let dh = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let cf = load_settings(&dh).cloudflare;
                    if !cf.use_wrangler {
                        return; // D1 원장은 wrangler 세션 기반 — API키 모드는 기존 HEAD 방식 유지
                    }
                    match cloudflare::d1_ensure_database(&cf.account_id, cf.d1_db()).await {
                        Ok(()) => eprintln!("[remote-db] D1 버전 원장 준비 완료 ({})", cf.d1_db()),
                        Err(e) => eprintln!("[remote-db] D1 원장 준비 실패 — 해시 폴백으로 동작: {}", e),
                    }
                });
            }

            // 원격 전용 동기화 루프 — 3초마다 변경 감지 즉시 업로드, 원격 변경은 D1 세대 조회(경량)로 감지
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut last_total: i64 = -1;
                let mut last_sync = chrono::Utc::now();
                let mut last_hash: Option<String> = None;
                // D1 세대 추적: 내가 마지막으로 본 원격 세대. -1이면 아직 모름(첫 조회에서 채움).
                let mut my_version: i64 = -1;
                let writer = hostname_label();
                let mut tick: u64 = 0;
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    tick += 1;
                    let cf = load_settings(&handle).cloudflare;
                    if !(cf.remote_db && cf.ready()) {
                        continue;
                    }
                    if !handle
                        .state::<RemoteSync>()
                        .active
                        .load(std::sync::atomic::Ordering::Relaxed)
                    {
                        continue; // 부팅 시 원격 로드 실패 세션 — 원격을 덮지 않는다
                    }
                    let bucket = if cf.db_bucket.trim().is_empty() {
                        cf.image_bucket.clone()
                    } else {
                        cf.db_bucket.clone()
                    };
                    if bucket.trim().is_empty() {
                        continue;
                    }

                    // 0) 동시 편집 잠금 — 약 30초마다 리스를 확인/갱신한다.
                    //    다른 컴퓨터가 편집 중이면 이 세션은 조회 전용(업로드 금지)으로 전환한다.
                    if tick % 10 == 1 {
                        let (is_editor, holder) = refresh_session_lease(&cf, &bucket, &writer).await;
                        let rs = handle.state::<RemoteSync>();
                        let was_editor = rs.editor.swap(is_editor, std::sync::atomic::Ordering::Relaxed);
                        if let Ok(mut h) = rs.holder.lock() {
                            *h = if is_editor { String::new() } else { holder.clone() };
                        }
                        if was_editor != is_editor {
                            if is_editor {
                                eprintln!("[sync-lock] 편집 권한 획득 — 이 컴퓨터에서 편집합니다");
                            } else {
                                eprintln!("[sync-lock] 다른 컴퓨터({})가 편집 중 — 이 창은 조회 전용으로 전환", holder);
                            }
                            let _ = handle.emit("sync-lock-changed", serde_json::json!({ "editor": is_editor, "holder": holder }));
                        }
                    }
                    let is_editor = handle
                        .state::<RemoteSync>()
                        .editor
                        .load(std::sync::atomic::Ordering::Relaxed);

                    // 1) 변경 감지 → 스냅샷 (락은 이 블록 동안만)
                    let snapshot: Option<std::path::PathBuf> = {
                        let state = handle.state::<AppState>();
                        let db = match state.db.lock() {
                            Ok(d) => d,
                            Err(_) => continue,
                        };
                        let total: i64 = db
                            .query_row("SELECT total_changes()", [], |r| r.get(0))
                            .unwrap_or(-1);
                        if total == last_total {
                            None
                        } else {
                            match remote_snapshot(&db, "remote_sync") {
                                Ok(tmp) => {
                                    last_total = total;
                                    Some(tmp)
                                }
                                Err(e) => {
                                    eprintln!("[remote-db] 스냅샷 실패: {}", e);
                                    None
                                }
                            }
                        }
                    };

                    if let Some(tmp) = snapshot {
                        // 조회 전용 세션(다른 컴퓨터가 편집 중)은 원격을 덮지 않는다 — 로컬 변경은 유지되지만 업로드는 보류.
                        if !is_editor {
                            let _ = std::fs::remove_file(&tmp);
                            continue;
                        }
                        // 2) 쓰기 발생 → 즉시 원격 업로드. wrangler 모드는 업로드 전 D1 세대 검사(옵티미스틱 락).
                        if let Ok(bytes) = std::fs::read(&tmp) {
                            let hash = cloudflare::sha256_hex(&bytes);
                            // D1 원장: 다른 컴퓨터가 먼저 올렸으면 내 업로드가 그걸 덮으므로, 먼저 수신부터 한다.
                            let mut skip_upload = false;
                            if cf.use_wrangler {
                                if let Ok(sv) = cloudflare::d1_get_version(&cf.account_id, cf.d1_db()).await {
                                    if upload_gate(my_version, sv.version, &sv.hash, last_hash.as_deref())
                                        == UploadGate::ReceiveFirst
                                    {
                                        eprintln!(
                                            "[remote-db] 업로드 보류 — 원격 세대 {}({}) > 내 세대 {} : 먼저 수신합니다",
                                            sv.version, sv.writer, my_version
                                        );
                                        if let Ok(Some((rb, _))) = cloudflare::r2_get(&cf, &bucket, cloudflare::KEY_DB_LIVE).await {
                                            if let Ok(total) = apply_remote_snapshot(&handle, &rb) {
                                                last_total = total;
                                                last_hash = Some(cloudflare::sha256_hex(&rb));
                                                my_version = sv.version;
                                                last_sync = chrono::Utc::now();
                                                let _ = handle.emit("db-synced", ());
                                            }
                                        }
                                        skip_upload = true;
                                    } else if my_version < 0 {
                                        my_version = sv.version;
                                    }
                                }
                            }
                            if !skip_upload {
                                match cloudflare::r2_put(
                                    &cf,
                                    &bucket,
                                    cloudflare::KEY_DB_LIVE,
                                    bytes,
                                    "application/octet-stream",
                                )
                                .await
                                {
                                    Ok(()) => {
                                        last_sync = chrono::Utc::now();
                                        last_hash = Some(hash.clone());
                                        // D1 세대 +1 — 실패해도 데이터는 R2에 안전(다음 틱에 세대만 재동기화)
                                        if cf.use_wrangler {
                                            match cloudflare::d1_bump_version(&cf.account_id, cf.d1_db(), my_version.max(0), &hash, &writer).await {
                                                Ok(v) => { my_version = v; }
                                                Err(e) => {
                                                    eprintln!("[remote-db] D1 세대 갱신 실패(다음 틱 재조정): {}", e);
                                                    my_version = -1;
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        eprintln!("[remote-db] 업로드 실패(3초 후 재시도): {}", e);
                                        last_total = -1;
                                    }
                                }
                            }
                        }
                        let _ = std::fs::remove_file(&tmp);
                    } else if cf.use_wrangler {
                        // wrangler 모드 수신: D1 세대 정수 조회(15초마다, 수 KB) — 세대가 앞서면 그때만 R2 GET.
                        // D1 실패 시 폴백: 60초마다 전체 GET 후 해시 비교(기존 방식).
                        if tick % 5 == 0 {
                            match cloudflare::d1_get_version(&cf.account_id, cf.d1_db()).await {
                                Ok(sv) => {
                                    if my_version < 0 {
                                        my_version = sv.version;
                                        if last_hash.is_none() && !sv.hash.is_empty() {
                                            last_hash = Some(sv.hash.clone());
                                        }
                                    } else if sv.version > my_version {
                                        match cloudflare::r2_get(&cf, &bucket, cloudflare::KEY_DB_LIVE).await {
                                            Ok(Some((bytes, _))) => match apply_remote_snapshot(&handle, &bytes) {
                                                Ok(total) => {
                                                    last_total = total;
                                                    last_hash = Some(cloudflare::sha256_hex(&bytes));
                                                    my_version = sv.version;
                                                    last_sync = chrono::Utc::now();
                                                    let _ = handle.emit("db-synced", ());
                                                    eprintln!("[remote-db] 원격 변경 수신(D1 세대 {} · {}) — 화면 갱신", sv.version, sv.writer);
                                                }
                                                Err(e) => eprintln!("[remote-db] 복원 실패: {}", e),
                                            },
                                            Ok(None) => {}
                                            Err(e) => eprintln!("[remote-db] 수신 실패: {}", e),
                                        }
                                    }
                                }
                                Err(_) if tick % 20 == 0 => {
                                    // D1 미가용 폴백 — 기존 전체 GET 해시 비교
                                    match cloudflare::r2_get(&cf, &bucket, cloudflare::KEY_DB_LIVE).await {
                                        Ok(Some((bytes, _))) => {
                                            let h = cloudflare::sha256_hex(&bytes);
                                            if last_hash.as_ref() != Some(&h) {
                                                match apply_remote_snapshot(&handle, &bytes) {
                                                    Ok(total) => {
                                                        last_total = total;
                                                        last_hash = Some(h);
                                                        last_sync = chrono::Utc::now();
                                                        let _ = handle.emit("db-synced", ());
                                                        eprintln!("[remote-db] 원격 변경 수신(해시 폴백) — 화면 갱신");
                                                    }
                                                    Err(e) => eprintln!("[remote-db] 복원 실패: {}", e),
                                                }
                                            } else if last_hash.is_none() {
                                                last_hash = Some(h);
                                            }
                                        }
                                        Ok(None) => {}
                                        Err(e) => eprintln!("[remote-db] 수신 실패: {}", e),
                                    }
                                }
                                Err(_) => {}
                            }
                        }
                    } else if tick % 10 == 0 {
                        // 3) 로컬 변경이 없을 때만 원격 변경 수신 (다른 컴퓨터의 저장 반영)
                        match cloudflare::r2_head(&cf, &bucket, cloudflare::KEY_DB_LIVE).await {
                            Ok(Some(remote_time))
                                if remote_time > last_sync + chrono::Duration::seconds(3) =>
                            {
                                match cloudflare::r2_get(&cf, &bucket, cloudflare::KEY_DB_LIVE)
                                    .await
                                {
                                    Ok(Some((bytes, _))) => {
                                        let restored = apply_remote_snapshot(&handle, &bytes);
                                        match restored {
                                            Ok(total) => {
                                                last_total = total;
                                                last_sync = remote_time;
                                                let _ = handle.emit("db-synced", ());
                                                eprintln!("[remote-db] 원격 변경 수신 — 화면 갱신");
                                            }
                                            Err(e) => eprintln!("[remote-db] 복원 실패: {}", e),
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(e) => eprintln!("[remote-db] 수신 실패: {}", e),
                                }
                            }
                            _ => {}
                        }
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_businesses,
            browser_bridge_config,
            browser_collect_active_tab,
            browser_bridge_open_pairing,
            browser_control,
            open_external_url,
            open_source_url,
            open_detail_preview,
            preview_market_payload,
            update_master_on_market,
            update_master_listing_on_market,
            check_market_listing,
            check_master_listings,
            compare_live_market_stocks,
            sync_live_market_stocks,
            sync_live_market_prices,
            apply_account_discount_prices,
            compare_master_with_market,
            collect_inquiries,
            list_inquiries,
            answer_inquiry,
            fetch_market_notices,
            reset_collected_products,
            list_collect_diffs,
            apply_collect_diff,
            import_image_from_url,
            add_business,
            delete_business,
            list_accounts,
            add_account,
            delete_account,
            save_credentials,
            save_market_discount_rates,
            toggle_account,
            list_orders,
            update_order_status,
            apply_order_status,
            list_settlements,
            fetch_settlements_api,
            coupang_settlement_summary,
            fetch_return_cancel_requests,
            coupang_cancel_order,
            naver_return_carriers,
            naver_get_probe,
            list_products,
            add_product,
            update_stock,
            update_product,
            move_product,
            register_product_to_market,
            list_master_products,
            import_product_to_master,
            import_products_to_masters,
            add_master_product,
            update_master_product,
            set_master_organize,
            domeme_search,
            domeme_import,
            domeme_sync_stock,
            system_status,
            reveal_path,
            ai_setup_assist,
            ai_setup_run,
            app_command,
            delete_master_product,
            delete_product,
            register_master_to_market,
            set_master_images,
            set_master_detail_images,
            extract_master_detail_images,
            refresh_master_from_markets,
            list_detail_frames,
            set_detail_frame,
            clean_master_detail_html,
            ai_organize_master,
            naver_check_keywords,
            push_master_to_accounts,
            save_and_push_master_market_values,
            get_app_settings,
            save_app_settings,
            list_images,
            save_image_tags,
            suggest_images_by_tags,
            import_images,
            import_image_data,
            delete_image,
            publish_image,
            publish_image_square,
            test_connection,
            collect_orders,
            collect_products,
            collect_product_details,
            ai_status,
            ai_login,
            ai_generate_detail,
            ai_parse_product_html,
            repair_database,
            sync_lock_status,
            list_db_backups,
            preview_db_backup,
            restore_db_backup,
            ai_generate_master_detail,
            ai_edit_image,
            ai_tidy_master_names,
            ai_thumbs_from_detail,
            ai_image_studio,
            ai_research,
            keyword_payload,
            collect_keywords,
            collect_best_keywords,
            list_keywords,
            delete_keyword,
            list_category_sets,
            save_category_set,
            delete_category_set,
            list_keyword_sets,
            save_keyword_set,
            delete_keyword_set,
            sync_market_categories,
            search_market_categories,
            market_category_counts,
            category_link_stats,
            link_categories,
            codex_review_category_links,
            find_category_link,
            browse_market_categories,
            list_category_links,
            update_category_link,
            delete_category_link,
            push_stock,
            push_selling,
            sync_soldout_all,
            coupang_places,
            naver_places,
            coupang_category_policy,
            naver_origin_areas,
            cf_backup_db,
            migrate_all_to_remote,
            cf_setup_wrangler,
            coupang_predict_category,
            ai_setup
        ])
        .run(tauri::generate_context!())
        .expect("error while running 스마트쿠 application");
}

/// DB 규칙 검증 — 커맨드가 쓰는 스키마 제약과 SQL 규칙을 임시 DB로 확인한다.
#[cfg(test)]
mod db_rule_tests {
    use super::*;

    fn seeded() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db::init_schema(&db).unwrap();
        db.execute(
            "INSERT INTO businesses (id, name, biz_no) VALUES (1, '가나상사', '123-45-67890')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO businesses (id, name, biz_no) VALUES (2, '다라상사', '')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label, credentials, connected)
             VALUES (1, 1, '쿠팡', '쿠팡 본계정', '{\"vendor_id\":\"A1\"}', 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label, connected)
             VALUES (2, 1, '스마트스토어', '스토어 본계정', 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (3, 2, '쿠팡', '다라 쿠팡')",
            [],
        )
        .unwrap();
        db
    }

    fn count(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// UT-P1-001 (ACC-001, ACC-006): 계정 조회는 사업자와 함께 정확히 나오고,
    /// 사업자를 지우면 연관 계정·주문이 고아로 남지 않는다.
    #[test]
    fn account_rows_join_their_business_and_delete_cleans_up() {
        let db = seeded();
        let rows: Vec<(i64, String, String, String, i64)> = db
            .prepare(
                "SELECT a.id, b.name, a.market, a.label, a.connected
                 FROM accounts a JOIN businesses b ON b.id = a.business_id
                 ORDER BY a.id",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], (1, "가나상사".into(), "쿠팡".into(), "쿠팡 본계정".into(), 1));
        assert_eq!(rows[2], (3, "다라상사".into(), "쿠팡".into(), "다라 쿠팡".into(), 0));

        // 자격증명 기본값은 빈 객체 — 저장 전 계정이 "키 있음"으로 세지 않는다
        let creds: String = db
            .query_row("SELECT credentials FROM accounts WHERE id=2", [], |r| r.get(0))
            .unwrap();
        assert_eq!(creds, "{}");
        assert_eq!(count_market_credentials(&db), 1);

        // 계정에 주문·업로드가 달린 상태에서 사업자 삭제 → 연쇄 삭제로 고아 행이 남지 않는다
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock) VALUES (1, '상품', 'SKU-1', 1000, 1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO master_uploads (master_id, account_id, market_sku) VALUES (1, 1, 'M-1')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO orders (account_id, order_no, product, qty, amount, buyer, status, date)
             VALUES (1, 'O-1', '상품', 1, 1000, '구매자', '결제완료', '2026-07-20')",
            [],
        )
        .unwrap();
        db.execute("DELETE FROM businesses WHERE id=1", []).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM accounts"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM orders"), 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM master_uploads"), 0);
        assert_eq!(
            count(&db, "SELECT COUNT(*) FROM master_products"),
            1,
            "원본 상품은 사업자에 매이지 않는다"
        );
    }

    /// UT-P1-002 (ORD-001): 같은 계정·주문번호는 몇 번을 수집해도 1행이고,
    /// 계정이 다르면 같은 주문번호라도 별개로 저장된다.
    #[test]
    fn order_collection_is_deduplicated_per_account_and_order_no() {
        let db = seeded();
        let insert = |account_id: i64, order_no: &str, status: &str| -> usize {
            db.execute(
                "INSERT OR IGNORE INTO orders
                   (account_id, order_no, product, qty, amount, buyer, status, date,
                    receiver, phone, address, memo)
                 VALUES (?1, ?2, '상품', 1, 1000, '구매자', ?3, '2026-07-20', '수령인', '01000000000', '주소', '')",
                params![account_id, order_no, status],
            )
            .unwrap()
        };

        assert_eq!(insert(1, "ORDER-1", "결제완료"), 1, "신규 주문은 저장된다");
        // 같은 페이지를 다시 수집 — 새 행이 생기지 않는다
        assert_eq!(insert(1, "ORDER-1", "배송중"), 0, "중복 수집은 무시된다");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM orders"), 1);
        let status: String = db
            .query_row("SELECT status FROM orders WHERE order_no='ORDER-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(status, "결제완료", "수집이 기존 행을 덮어쓰지 않는다");

        // 다른 계정의 같은 주문번호는 별개 행
        assert_eq!(insert(2, "ORDER-1", "결제완료"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM orders"), 2);

        // 계정별 주문번호 UNIQUE 제약이 실제로 걸려 있다
        let violated = db.execute(
            "INSERT INTO orders (account_id, order_no, product, qty, amount, buyer, status, date)
             VALUES (1, 'ORDER-1', '상품', 1, 1000, '구매자', '결제완료', '2026-07-20')",
            [],
        );
        assert!(violated.is_err(), "UNIQUE(account_id, order_no)가 없다");
    }

    /// UT-P2-008 (ORD-002): 사업자·계정·상태 필터의 교집합과 정렬이 정확하다.
    #[test]
    fn order_filters_intersect_and_sort_as_expected() {
        let db = seeded();
        let add = |account_id: i64, order_no: &str, status: &str, date: &str| {
            db.execute(
                "INSERT INTO orders (account_id, order_no, product, qty, amount, buyer, status, date)
                 VALUES (?1, ?2, '상품', 1, 1000, '구매자', ?3, ?4)",
                params![account_id, order_no, status, date],
            )
            .unwrap();
        };
        add(1, "A-1", "결제완료", "2026-07-20");
        add(1, "A-2", "배송중", "2026-07-22");
        add(2, "B-1", "결제완료", "2026-07-21");
        add(3, "C-1", "결제완료", "2026-07-23"); // 다른 사업자

        let filtered = |business: Option<i64>, account: Option<i64>, status: Option<&str>| -> Vec<String> {
            db.prepare(
                "SELECT o.order_no FROM orders o
                 JOIN accounts a ON a.id = o.account_id
                 WHERE (?1 IS NULL OR a.business_id = ?1)
                   AND (?2 IS NULL OR o.account_id = ?2)
                   AND (?3 IS NULL OR o.status = ?3)
                 ORDER BY o.date DESC, o.id DESC",
            )
            .unwrap()
            .query_map(params![business, account, status], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
        };

        assert_eq!(filtered(None, None, None), vec!["C-1", "A-2", "B-1", "A-1"]);
        assert_eq!(filtered(Some(1), None, None), vec!["A-2", "B-1", "A-1"]);
        assert_eq!(filtered(Some(1), Some(1), None), vec!["A-2", "A-1"]);
        assert_eq!(filtered(Some(1), None, Some("결제완료")), vec!["B-1", "A-1"]);
        assert_eq!(filtered(Some(1), Some(1), Some("결제완료")), vec!["A-1"]);
        // 교집합이 비면 빈 결과 (오류가 아니다)
        assert!(filtered(Some(2), Some(1), None).is_empty());
        assert!(filtered(None, None, Some("반품완료")).is_empty());
    }

    /// UT-P1-013 (MST-002): 원본을 지우면 그 원본의 업로드 연결만 함께 사라지고
    /// 다른 원본·계정 데이터는 남는다.
    #[test]
    fn deleting_a_master_removes_only_its_own_links() {
        let db = seeded();
        for (id, sku) in [(1, "SKU-1"), (2, "SKU-2")] {
            db.execute(
                "INSERT INTO master_products (id, name, sku, price, stock) VALUES (?1, '상품', ?2, 1000, 1)",
                params![id, sku],
            )
            .unwrap();
            db.execute(
                "INSERT INTO master_uploads (master_id, account_id, market_sku) VALUES (?1, 1, ?2)",
                params![id, format!("M-{id}")],
            )
            .unwrap();
        }
        db.execute("DELETE FROM master_products WHERE id=1", []).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM master_products"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM master_uploads"), 1);
        let left: i64 = db
            .query_row("SELECT master_id FROM master_uploads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM accounts"), 3, "계정은 그대로");
    }

    /// UT-P1-022 (CAT-003): 카테고리 연결은 (네이버코드, 쿠팡코드) 쌍으로 유일하고,
    /// 한쪽만 채운 연결도 보존된다.
    #[test]
    fn category_links_are_unique_per_pair_and_keep_partial_values() {
        let db = seeded();
        let link = |naver: &str, coupang: &str, name: &str| -> rusqlite::Result<usize> {
            db.execute(
                "INSERT INTO category_links (naver_code, coupang_code, name) VALUES (?1, ?2, ?3)",
                params![naver, coupang, name],
            )
        };
        link("50000001", "80000001", "티셔츠").unwrap();
        // 같은 쌍 재등록은 UNIQUE 위반
        assert!(link("50000001", "80000001", "티셔츠(중복)").is_err());
        // 한쪽만 다르면 다른 연결이다
        link("50000001", "80000002", "긴팔티").unwrap();
        // 한쪽만 채운 연결도 저장된다 (반대쪽은 나중에 채움)
        link("50000003", "", "미정 쿠팡").unwrap();
        link("", "80000003", "미정 네이버").unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM category_links"), 4);

        // 부분 연결을 채워도 다른 행은 건드리지 않는다
        db.execute(
            "UPDATE category_links SET coupang_code='80000009' WHERE naver_code='50000003'",
            [],
        )
        .unwrap();
        let filled: String = db
            .query_row(
                "SELECT coupang_code FROM category_links WHERE naver_code='50000003'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(filled, "80000009");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM category_links"), 4);

        // 삭제는 지정한 쌍만 지운다
        db.execute(
            "DELETE FROM category_links WHERE naver_code='50000001' AND coupang_code='80000002'",
            [],
        )
        .unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM category_links"), 3);
        assert_eq!(
            count(
                &db,
                "SELECT COUNT(*) FROM category_links WHERE naver_code='50000001' AND coupang_code='80000001'"
            ),
            1
        );
    }

    /// UT-P1-021 (CAT-001): 카테고리 동기화는 (마켓, 코드)별 upsert라 재실행해도 멱등이다.
    #[test]
    fn category_sync_upserts_by_market_and_code() {
        let db = seeded();
        let upsert = |market: &str, code: &str, name: &str, full: &str, leaf: i64| {
            db.execute(
                "INSERT INTO market_categories (market, code, name, full_name, leaf)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(market, code) DO UPDATE SET
                   name=excluded.name, full_name=excluded.full_name, leaf=excluded.leaf",
                params![market, code, name, full, leaf],
            )
            .unwrap();
        };
        upsert("스마트스토어", "50000001", "티셔츠", "패션>티셔츠", 1);
        upsert("쿠팡", "50000001", "다른 마켓 같은 코드", "생활>주방", 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM market_categories"), 2);

        // 이름이 바뀐 페이지를 다시 수집 — 행 수는 그대로, 값만 최신화
        upsert("스마트스토어", "50000001", "반팔 티셔츠", "패션>티셔츠>반팔", 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM market_categories"), 2);
        let (name, full): (String, String) = db
            .query_row(
                "SELECT name, full_name FROM market_categories WHERE market='스마트스토어' AND code='50000001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(name, "반팔 티셔츠");
        assert_eq!(full, "패션>티셔츠>반팔");
        // 쿠팡 행은 영향을 받지 않는다
        let coupang: String = db
            .query_row(
                "SELECT name FROM market_categories WHERE market='쿠팡' AND code='50000001'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(coupang, "다른 마켓 같은 코드");
    }

    /// UT-P1-025 (REC-002): 손상된 JSON 셀만 기본값으로 되돌리고 정상 사용자값은 건드리지 않는다.
    #[test]
    fn repair_restores_only_broken_json_cells() {
        let db = seeded();
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock, options, registration, labels)
             VALUES (1, '정상', 'OK-1', 1000, 1,
                     '{\"naver\":{\"groups\":[]}}', '{\"naver_name\":\"내 이름\"}', '[\"여름\"]')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock, options, registration, labels)
             VALUES (2, '손상', 'BAD-1', 2000, 2, '{깨진', 'not json', '[[')",
            [],
        )
        .unwrap();

        let report = repair_db_conn(&db).unwrap();
        assert_eq!(report["repaired_cells"], 3, "손상된 3개 셀만 복구: {report}");

        let broken: (String, String, String) = db
            .query_row(
                "SELECT options, registration, labels FROM master_products WHERE id=2",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(broken, ("[]".into(), "{}".into(), "[]".into()));

        let intact: (String, String, String) = db
            .query_row(
                "SELECT options, registration, labels FROM master_products WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(intact.0, "{\"naver\":{\"groups\":[]}}");
        assert_eq!(intact.1, "{\"naver_name\":\"내 이름\"}");
        assert_eq!(intact.2, "[\"여름\"]");

        // 재실행은 멱등 — 더 고칠 것이 없다
        let again = repair_db_conn(&db).unwrap();
        assert_eq!(again["repaired_cells"], 0);
    }

    /// UT-P1-025 (REC-002): 손상 판정이 비정상적으로 많으면 탐지 오류로 보고 아무것도 바꾸지 않는다.
    #[test]
    fn repair_skips_when_almost_every_cell_looks_broken() {
        let db = seeded();
        for id in 1..=100 {
            db.execute(
                "INSERT INTO master_products (id, name, sku, price, stock, options)
                 VALUES (?1, '상품', ?2, 1000, 1, '{깨진')",
                params![id, format!("SKU-{id}")],
            )
            .unwrap();
        }
        let report = repair_db_conn(&db).unwrap();
        assert_eq!(report["repaired_cells"], 0);
        assert_eq!(report["skipped_suspicious"]["master_products.options"], 100);
        let still_broken: String = db
            .query_row("SELECT options FROM master_products WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(still_broken, "{깨진", "판단 보류 시 원본을 바꾸지 않는다");
    }

    /// UT-P1-029 (MKT-003): 마켓 상품 수정은 대상 행만 바꾸고 재조회 결과가 같다.
    #[test]
    fn market_product_updates_touch_only_the_target_row() {
        let db = seeded();
        for (id, sku, stock) in [(1, "P-1", 5), (2, "P-2", 9)] {
            db.execute(
                "INSERT INTO products (id, account_id, name, sku, price, stock, status)
                 VALUES (?1, 1, '마켓상품', ?2, 10000, ?3, '판매중')",
                params![id, sku, stock],
            )
            .unwrap();
        }
        db.execute(
            "UPDATE products SET stock=?1, status=?2 WHERE id=?3",
            params![0, "품절", 1],
        )
        .unwrap();
        let rows: Vec<(i64, i64, String)> = db
            .prepare("SELECT id, stock, status FROM products ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0], (1, 0, "품절".into()));
        assert_eq!(rows[1], (2, 9, "판매중".into()));

        // 계정을 지우면 그 계정 상품만 사라진다
        db.execute(
            "INSERT INTO products (id, account_id, name, sku, price, stock, status)
             VALUES (3, 2, '스토어상품', 'P-3', 10000, 1, '판매중')",
            [],
        )
        .unwrap();
        db.execute("DELETE FROM accounts WHERE id=1", []).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM products"), 1);
        let left: i64 = db
            .query_row("SELECT account_id FROM products", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2);
    }

    /// UT-P1-006 (INQ-001): 문의는 계정·문의ID로 중복 없이 저장되고,
    /// 답변 실패가 답변완료로 기록되지 않는다.
    #[test]
    fn inquiries_deduplicate_and_only_successful_answers_are_recorded() {
        let db = seeded();
        let collect = |account_id: i64, inquiry_id: &str, title: &str| -> usize {
            db.execute(
                "INSERT OR IGNORE INTO inquiries
                   (account_id, inquiry_id, kind, product_name, title, question, asked_at)
                 VALUES (?1, ?2, '상품문의', '상품', ?3, '질문 내용', '2026-07-20')",
                params![account_id, inquiry_id, title],
            )
            .unwrap()
        };
        assert_eq!(collect(1, "Q-1", "배송 문의"), 1);
        assert_eq!(collect(1, "Q-1", "배송 문의(재수집)"), 0, "중복 문의는 무시");
        assert_eq!(collect(2, "Q-1", "다른 계정 같은 번호"), 1);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM inquiries"), 2);

        // 수집 직후에는 미답변
        let answered: i64 = db
            .query_row(
                "SELECT answered FROM inquiries WHERE account_id=1 AND inquiry_id='Q-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(answered, 0);

        // 답변 성공 시에만 answered=1로 기록한다 (API 실패 시 이 UPDATE를 하지 않는다)
        let mark_answered = |answer: &str| {
            db.execute(
                "UPDATE inquiries SET answered=1, answer=?1 WHERE account_id=1 AND inquiry_id='Q-1'",
                params![answer],
            )
            .unwrap();
        };
        // 실패 경로 — 아무 것도 바뀌지 않은 상태를 확인
        let (answered, answer): (i64, String) = db
            .query_row(
                "SELECT answered, answer FROM inquiries WHERE account_id=1 AND inquiry_id='Q-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(answered, 0);
        assert!(answer.is_empty());

        // 성공 경로
        mark_answered("오늘 출고됩니다");
        let (answered, answer): (i64, String) = db
            .query_row(
                "SELECT answered, answer FROM inquiries WHERE account_id=1 AND inquiry_id='Q-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(answered, 1);
        assert_eq!(answer, "오늘 출고됩니다");

        // 답변 후 재수집이 답변을 지우지 않는다
        assert_eq!(collect(1, "Q-1", "배송 문의"), 0);
        let answered: i64 = db
            .query_row(
                "SELECT answered FROM inquiries WHERE account_id=1 AND inquiry_id='Q-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(answered, 1);
    }

    /// UT-P1-040 (AST-002): 비서 조회 명령의 집계가 기간·상태별로 정확하다.
    #[test]
    fn assistant_queries_aggregate_orders_and_recent_products() {
        let db = seeded();
        let add_order = |order_no: &str, status: &str, amount: i64, days_ago: i64| {
            db.execute(
                "INSERT INTO orders (account_id, order_no, product, qty, amount, buyer, status, date)
                 VALUES (1, ?1, '상품', 1, ?2, '구매자', ?3, date('now', ?4))",
                params![order_no, amount, status, format!("-{days_ago} days")],
            )
            .unwrap();
        };
        add_order("O-1", "결제완료", 10_000, 0);
        add_order("O-2", "배송중", 20_000, 3);
        add_order("O-3", "결제완료", 30_000, 6);
        add_order("O-4", "취소완료", 40_000, 10); // 7일 밖

        let summary = |days: i64| -> (i64, i64) {
            db.query_row(
                "SELECT COUNT(*), COALESCE(SUM(amount),0) FROM orders WHERE date >= date('now', ?1)",
                params![format!("-{days} days")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(summary(7), (3, 60_000), "최근 7일 집계");
        assert_eq!(summary(30), (4, 100_000));
        assert_eq!(summary(1), (1, 10_000));

        // 상태별 건수·금액
        let by_status: Vec<(String, i64, i64)> = db
            .prepare(
                "SELECT status, COUNT(*), COALESCE(SUM(amount),0) FROM orders
                 WHERE date >= date('now', '-7 days') GROUP BY status ORDER BY COUNT(*) DESC",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(by_status[0], ("결제완료".to_string(), 2, 40_000));
        assert_eq!(by_status[1], ("배송중".to_string(), 1, 20_000));

        // products-recent — created_at이 빈 값이면 기간 조회에서 제외한다
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock, created_at)
             VALUES (1, '오늘 등록', 'R-1', 1000, 1, datetime('now','localtime'))",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock, created_at)
             VALUES (2, '오래 전 등록', 'R-2', 1000, 0, datetime('now','localtime','-40 days'))",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock, created_at)
             VALUES (3, '등록일 미상', 'R-3', 1000, 1, '')",
            [],
        )
        .unwrap();
        // 트리거가 채운 값을 지워 '등록일을 모르는 옛 상품' 상태로 만든다 (백필이 남기는 상태)
        db.execute("UPDATE master_products SET created_at='' WHERE sku='R-3'", [])
            .unwrap();

        let recent = |days: i64| -> (i64, i64, i64) {
            db.query_row(
                "SELECT COUNT(*),
                        SUM(CASE WHEN NOT EXISTS(SELECT 1 FROM master_uploads u WHERE u.master_id=m.id AND u.uploaded_at!='') THEN 1 ELSE 0 END),
                        SUM(CASE WHEN m.stock=0 THEN 1 ELSE 0 END)
                 FROM master_products m
                 WHERE m.created_at != '' AND m.created_at >= datetime('now','localtime',?1)",
                params![format!("-{days} days")],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                        r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    ))
                },
            )
            .unwrap()
        };
        assert_eq!(recent(1), (1, 1, 0), "오늘 등록 1건, 미배포 1건");
        assert_eq!(recent(60), (2, 2, 1), "품절 1건 포함");

        // 배포된 상품은 미배포 집계에서 빠진다
        db.execute(
            "INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at)
             VALUES (1, 1, 'M-1', '2026-07-25 10:00:00')",
            [],
        )
        .unwrap();
        assert_eq!(recent(1), (1, 0, 0));
    }

    /// UT-P2-001 (IMG-002): 이미지 태그는 파일명 기준으로 갱신되고 삭제 후 남지 않는다.
    #[test]
    fn image_tags_upsert_by_name_and_disappear_on_delete() {
        let db = seeded();
        let set_tags = |name: &str, tags: &str| {
            db.execute(
                "INSERT INTO image_tags (name, tags) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET tags=excluded.tags",
                params![name, tags],
            )
            .unwrap();
        };
        set_tags("photo-1.jpg", r#"["여름","티셔츠"]"#);
        set_tags("photo-2.jpg", r#"["겨울"]"#);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM image_tags"), 2);

        // 같은 파일명 재저장은 행을 늘리지 않고 값만 바꾼다
        set_tags("photo-1.jpg", r#"["여름","반팔","세일"]"#);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM image_tags"), 2);
        let tags: String = db
            .query_row("SELECT tags FROM image_tags WHERE name='photo-1.jpg'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<String>>(&tags).unwrap(),
            vec!["여름", "반팔", "세일"]
        );

        // 태그 검색 — JSON 배열 안을 본다
        let found: Vec<String> = db
            .prepare(
                "SELECT name FROM image_tags
                 WHERE EXISTS(SELECT 1 FROM json_each(tags) WHERE value = ?1)
                 ORDER BY name",
            )
            .unwrap()
            .query_map(params!["여름"], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(found, vec!["photo-1.jpg"]);

        // 이미지가 지워지면 태그도 함께 정리된다
        db.execute("DELETE FROM image_tags WHERE name='photo-1.jpg'", []).unwrap();
        assert_eq!(count(&db, "SELECT COUNT(*) FROM image_tags"), 1);
        let leftover: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM image_tags WHERE name='photo-1.jpg'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(leftover, 0);
    }

    /// UT-P2-002 (HTML-004): 상세 프레임은 (범위, 참조ID)별 1행으로 upsert된다.
    #[test]
    fn detail_frames_upsert_per_scope_and_reference() {
        let db = seeded();
        let save = |scope: &str, ref_id: i64, top: &str, bottom: &str| {
            db.execute(
                "INSERT INTO detail_frames (scope, ref_id, top_images, bottom_images)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(scope, ref_id) DO UPDATE SET
                   top_images=excluded.top_images, bottom_images=excluded.bottom_images",
                params![scope, ref_id, top, bottom],
            )
            .unwrap();
        };
        save("global", 0, r#"["top.jpg"]"#, r#"["bottom.jpg"]"#);
        save("business", 1, r#"["biz-top.jpg"]"#, "[]");
        save("account", 1, "[]", r#"["acc-bottom.jpg"]"#);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM detail_frames"), 3);

        // 같은 범위·참조ID 재저장은 값만 바꾼다
        save("global", 0, r#"["new-top.jpg"]"#, "[]");
        assert_eq!(count(&db, "SELECT COUNT(*) FROM detail_frames"), 3);
        let (top, bottom): (String, String) = db
            .query_row(
                "SELECT top_images, bottom_images FROM detail_frames WHERE scope='global' AND ref_id=0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(top, r#"["new-top.jpg"]"#);
        assert_eq!(bottom, "[]");

        // 다른 범위의 값은 영향을 받지 않는다
        let biz: String = db
            .query_row(
                "SELECT top_images FROM detail_frames WHERE scope='business' AND ref_id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(biz, r#"["biz-top.jpg"]"#);
    }

    /// UT-P2-011 (AST-006): 상품 생성은 이름을 요구하고, 음수 가격·재고를 0으로 보정한다.
    #[test]
    fn create_product_requires_a_name_and_clamps_negative_numbers() {
        // 이름 판정은 app_command와 같은 규칙 (공백만 있으면 없는 것으로 본다)
        let name_of = |raw: &str| raw.trim().to_string();
        for empty in ["", "   ", "\t"] {
            assert!(name_of(empty).is_empty(), "{empty:?}는 상품명으로 인정되지 않는다");
        }
        assert_eq!(name_of("  텀블러 "), "텀블러");

        // 숫자 파싱과 보정
        let number_of = |raw: Option<&str>| -> i64 {
            raw.and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0).max(0)
        };
        assert_eq!(number_of(Some("15000")), 15_000);
        assert_eq!(number_of(Some(" 15000 ")), 15_000);
        assert_eq!(number_of(Some("-500")), 0, "음수 가격은 0으로 보정");
        assert_eq!(number_of(Some("공짜")), 0);
        assert_eq!(number_of(None), 0);

        // 실제 INSERT — 자동 SKU는 유일하고 created_at이 채워진다
        let db = seeded();
        let insert = |name: &str, price: i64, stock: i64, sku: &str| {
            db.execute(
                "INSERT INTO master_products (name, sku, price, stock) VALUES (?1, ?2, ?3, ?4)",
                params![name, sku, price.max(0), stock.max(0)],
            )
            .unwrap();
        };
        insert("텀블러", 15_000, 3, "SKU-260725120000001");
        insert("머그컵", -500, -3, "SKU-260725120000002");

        let row = |sku: &str| -> (String, i64, i64, String) {
            db.query_row(
                "SELECT name, price, stock, created_at FROM master_products WHERE sku=?1",
                params![sku],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
        };
        let (name, price, stock, created) = row("SKU-260725120000001");
        assert_eq!(name, "텀블러");
        assert_eq!(price, 15_000);
        assert_eq!(stock, 3);
        assert!(!created.is_empty(), "생성 시각이 자동 기록된다");

        let (_, price, stock, _) = row("SKU-260725120000002");
        assert_eq!(price, 0);
        assert_eq!(stock, 0);

        // 같은 SKU는 두 번 만들 수 없다 (자동 발급 SKU의 유일성 제약)
        let duplicated = db.execute(
            "INSERT INTO master_products (name, sku, price, stock) VALUES ('중복', 'SKU-260725120000001', 1000, 1)",
            [],
        );
        assert!(duplicated.is_err());
    }

    /// UT-P1-038 (AST-005): 마켓 즉시 반영 명령은 배포된 상품만 대상으로 삼는다.
    #[test]
    fn market_actions_target_only_deployed_products() {
        let db = seeded();
        // 계정 1(쿠팡)·2(스마트스토어)에 배포된 상품과, 지원하지 않는 마켓 계정의 상품
        db.execute(
            "INSERT INTO accounts (id, business_id, market, label) VALUES (4, 1, '11번가', '레거시')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO products (id, account_id, name, sku, price, stock, status)
             VALUES (1, 1, '배포 티셔츠', 'D-1', 10000, 5, '판매중')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO products (id, account_id, name, sku, price, stock, status)
             VALUES (2, 2, '배포 티셔츠 스토어', 'D-2', 10000, 5, '판매중')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO products (id, account_id, name, sku, price, stock, status)
             VALUES (3, 4, '11번가 티셔츠', 'D-3', 10000, 5, '판매중')",
            [],
        )
        .unwrap();
        // 아직 어느 마켓에도 올리지 않은 원본은 products에 없다
        db.execute(
            "INSERT INTO master_products (id, name, sku, price, stock) VALUES (1, '미배포 티셔츠', 'M-1', 10000, 1)",
            [],
        )
        .unwrap();

        let targets: Vec<(i64, String, String)> = db
            .prepare(
                "SELECT p.id, p.name, a.market FROM products p JOIN accounts a ON a.id = p.account_id
                 WHERE (p.name LIKE ?1 OR p.sku LIKE ?1) AND a.market IN ('스마트스토어','쿠팡')
                 ORDER BY p.id DESC LIMIT 50",
            )
            .unwrap()
            .query_map(params!["%티셔츠%"], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();

        assert_eq!(targets.len(), 2, "지원 마켓에 배포된 상품만 대상");
        let markets: Vec<&str> = targets.iter().map(|(_, _, m)| m.as_str()).collect();
        assert!(markets.contains(&"쿠팡"));
        assert!(markets.contains(&"스마트스토어"));
        assert!(
            !targets.iter().any(|(_, n, _)| n.contains("11번가")),
            "지원하지 않는 마켓은 제외"
        );
        assert!(
            !targets.iter().any(|(_, n, _)| n.contains("미배포")),
            "배포되지 않은 원본은 제외"
        );

        // 검색어에 맞는 배포 상품이 없으면 빈 목록 (오류가 아니다)
        let none: Vec<i64> = db
            .prepare(
                "SELECT p.id FROM products p JOIN accounts a ON a.id = p.account_id
                 WHERE (p.name LIKE ?1 OR p.sku LIKE ?1) AND a.market IN ('스마트스토어','쿠팡')",
            )
            .unwrap()
            .query_map(params!["%존재하지않음%"], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(none.is_empty());
    }
}

/// 외부 링크·미리보기 안전 규칙 (COM-005)
#[cfg(test)]
mod external_link_tests {
    use super::*;

    /// UT-P1-028 (COM-005): 공식 안내 링크는 HTTPS + 허용 도메인만 열린다.
    #[test]
    fn only_https_approved_domains_open_as_official_links() {
        for url in [
            "https://wing.coupang.com/",
            "https://sell.smartstore.naver.com/#/home/about",
            "https://dash.cloudflare.com/login",
            // 서브도메인은 허용된다
            "https://help.coupang.com/faq",
            "https://gist.github.com/anthropics",
        ] {
            assert!(approved_external_url(url).is_ok(), "{url}는 허용되어야 한다");
        }

        // 위험 스킴 — 어떤 도메인이어도 거부
        for url in [
            "http://wing.coupang.com/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,<script>alert(1)</script>",
            "ftp://wing.coupang.com/",
            "vbscript:msgbox(1)",
            "not a url",
            "",
        ] {
            assert!(approved_external_url(url).is_err(), "{url:?}는 거부되어야 한다");
        }

        // 도메인 위장 — 접미사만 같은 호스트는 통과하면 안 된다
        for url in [
            "https://evil.com/wing.coupang.com",
            "https://coupang.com.evil.com/",
            "https://notcoupang.com/",
            "https://dash.cloudflare.com.attacker.net/",
            "https://github.com.evil.io/",
        ] {
            assert!(
                approved_external_url(url).is_err(),
                "{url}는 위장 도메인이라 거부되어야 한다"
            );
        }
    }

    /// UT-P1-028 (COM-005): 사용자가 저장한 소싱처 링크는 http/https만 열린다.
    #[test]
    fn source_links_allow_only_http_schemes() {
        for url in [
            "https://domeggook.com/12345",
            "http://sourcing.example.com/item?id=1",
            "  https://www.amazon.com/dp/B00TEST  ",
        ] {
            assert!(allowed_source_url(url).is_ok(), "{url:?}는 허용되어야 한다");
        }
        for url in [
            "javascript:alert(1)",
            "file:///Users/me/secret.txt",
            "data:text/html,<script>alert(1)</script>",
            "chrome-extension://abcd/popup.html",
            "about:blank",
            "sourcing.example.com",
            "",
        ] {
            assert!(allowed_source_url(url).is_err(), "{url:?}는 거부되어야 한다");
        }
    }
}

/// 원본 공통값 전파 규칙 (MST-004)
#[cfg(test)]
mod cross_market_defaults_tests {
    use super::*;

    /// UT-P1-014 (MST-004): 사용자가 직접 정한 마켓 값은 절대 덮이지 않고,
    /// 비어 있는 값만 공통값을 받는다 — 조합 전체에서 성립한다.
    #[test]
    fn only_empty_market_values_receive_the_shared_default() {
        // (네이버 값, 쿠팡 값) 조합 전수 — 빈 값·공통값과 같음·사용자 지정
        let variants = ["", "원본 이름", "내가 고친 이름"];
        for naver in variants {
            for coupang in variants {
                let mut registration = serde_json::json!({
                    "naver_name": naver,
                    "coupang_name": coupang,
                });
                fill_cross_market_defaults(&mut registration, "스마트스토어", "원본 이름", 10_000);

                fn expect(before: &str) -> &str {
                    if before.is_empty() {
                        "원본 이름"
                    } else {
                        before
                    }
                }
                assert_eq!(
                    registration["naver_name"], expect(naver),
                    "naver={naver:?} coupang={coupang:?}"
                );
                assert_eq!(
                    registration["coupang_name"], expect(coupang),
                    "naver={naver:?} coupang={coupang:?}"
                );
            }
        }
    }

    /// UT-P1-014 (MST-004): 가격·키워드 전파도 같은 규칙을 따른다.
    #[test]
    fn shared_price_and_keywords_follow_the_same_rule() {
        // 가격이 비어 있으면 원본가를 받고, 지정돼 있으면 유지
        let mut empty = serde_json::json!({});
        fill_cross_market_defaults(&mut empty, "쿠팡", "상품", 12_000);
        assert_eq!(empty["naver_price"], "12000");
        assert_eq!(empty["coupang_price"], "12000");

        let mut explicit = serde_json::json!({ "naver_price": "9900" });
        fill_cross_market_defaults(&mut explicit, "쿠팡", "상품", 12_000);
        assert_eq!(explicit["naver_price"], "9900", "사용자 지정가는 유지");
        assert_eq!(explicit["coupang_price"], "12000");

        // 가격이 0 이하이면 어떤 마켓 가격도 만들지 않는다
        let mut zero = serde_json::json!({});
        fill_cross_market_defaults(&mut zero, "쿠팡", "상품", 0);
        assert!(zero["naver_price"].as_str().is_none());
        assert!(zero["coupang_price"].as_str().is_none());

        // 키워드는 수집한 마켓 → 반대 마켓으로만 복사되고, 반대쪽에 값이 있으면 유지
        let mut from_coupang = serde_json::json!({ "coupang_keywords": "여름, 반팔" });
        fill_cross_market_defaults(&mut from_coupang, "쿠팡", "상품", 10_000);
        assert_eq!(from_coupang["naver_keywords"], "여름, 반팔");

        let mut both = serde_json::json!({
            "coupang_keywords": "여름, 반팔",
            "naver_keywords": "내 키워드",
        });
        fill_cross_market_defaults(&mut both, "쿠팡", "상품", 10_000);
        assert_eq!(both["naver_keywords"], "내 키워드");
        assert_eq!(both["coupang_keywords"], "여름, 반팔");

        // 반대 방향(스마트스토어에서 수집)도 대칭이다
        let mut from_naver = serde_json::json!({ "naver_keywords": "겨울, 패딩" });
        fill_cross_market_defaults(&mut from_naver, "스마트스토어", "상품", 10_000);
        assert_eq!(from_naver["coupang_keywords"], "겨울, 패딩");
    }
}

/// AI 비서 옵션 일괄 조작 (AST-004)
#[cfg(test)]
mod assistant_option_batch_tests {
    use super::*;

    fn options_json() -> String {
        serde_json::json!({
            "naver": {
                "groups": [{
                    "title": "색상",
                    "items": [
                        { "value": "화이트", "price": 0, "stock": 5, "source_value": "White" },
                        { "value": "블랙", "price": 0, "stock": 3 }
                    ]
                }],
                "combos": [
                    { "values": ["화이트"], "price": 0, "stock": 5, "sku": "W" },
                    { "values": ["블랙"], "price": 0, "stock": 3, "sku": "B" }
                ]
            },
            "coupang": {
                "groups": [{
                    "title": "색상",
                    "items": [{ "value": "화이트", "price": 0, "stock": 2 }]
                }],
                "combos": [{ "values": ["화이트"], "price": 0, "stock": 2, "sku": "CW" }]
            }
        })
        .to_string()
    }

    /// UT-P1-037 (AST-004): 옵션 이름을 바꿔도 수집처 연결값은 보존되고,
    /// 이미 연결값이 있으면 최초 1회 백필을 다시 덮지 않는다.
    #[test]
    fn renaming_an_option_backfills_the_source_link_only_once() {
        // 1차 rename — source_value가 없던 "블랙"에 원본값이 백필된다
        let (v, hits) = apply_option_batch("rename-option", &options_json(), "블랙", "차콜", 0);
        assert_eq!(hits, 2, "그룹 아이템 1 + 조합 1");
        let item = &v["naver"]["groups"][0]["items"][1];
        assert_eq!(item["value"], "차콜");
        assert_eq!(item["source_value"], "블랙", "수집처 연결값이 채워진다");
        assert_eq!(v["naver"]["combos"][1]["values"][0], "차콜");
        assert_eq!(v["naver"]["combos"][1]["source_values"][0], "블랙");

        // 2차 rename — 이미 있는 연결값은 유지된다 (원래 수집처 이름이 살아남는다)
        let (again, hits) = apply_option_batch("rename-option", &v.to_string(), "차콜", "다크그레이", 0);
        assert_eq!(hits, 2);
        let item = &again["naver"]["groups"][0]["items"][1];
        assert_eq!(item["value"], "다크그레이");
        assert_eq!(item["source_value"], "블랙", "최초 원본값이 유지된다");
        assert_eq!(again["naver"]["combos"][1]["source_values"][0], "블랙");

        // 이미 연결값이 있던 옵션도 그대로다
        let (renamed, _) = apply_option_batch("rename-option", &options_json(), "화이트", "아이보리", 0);
        assert_eq!(renamed["naver"]["groups"][0]["items"][0]["source_value"], "White");
        assert_eq!(renamed["naver"]["groups"][0]["items"][0]["value"], "아이보리");
    }

    /// UT-P1-037 (AST-004): 재고·추가금은 대상 옵션값이 포함된 조합만 바꾼다.
    #[test]
    fn option_stock_and_price_change_only_matching_combinations() {
        let (v, hits) = apply_option_batch("set-option-stock", &options_json(), "화이트", "", 0);
        assert_eq!(hits, 4, "두 마켓의 그룹 아이템 2 + 조합 2");
        // 화이트 조합만 0, 블랙 조합은 그대로
        assert_eq!(v["naver"]["combos"][0]["stock"], 0);
        assert_eq!(v["naver"]["combos"][1]["stock"], 3);
        assert_eq!(v["coupang"]["combos"][0]["stock"], 0);
        // 이름은 바뀌지 않는다
        assert_eq!(v["naver"]["groups"][0]["items"][0]["value"], "화이트");

        // 음수 재고는 0으로 보정
        let (v, _) = apply_option_batch("set-option-stock", &options_json(), "블랙", "", -10);
        assert_eq!(v["naver"]["combos"][1]["stock"], 0);

        // 추가금은 음수도 허용 (할인 조합)
        let (v, _) = apply_option_batch("set-option-price", &options_json(), "블랙", "", -500);
        assert_eq!(v["naver"]["combos"][1]["price"], -500);
        assert_eq!(v["naver"]["combos"][0]["price"], 0, "다른 조합은 불변");
    }

    /// UT-P1-037 (AST-004): 매칭이 없으면 아무것도 바꾸지 않는다.
    #[test]
    fn a_missing_option_value_changes_nothing() {
        let before = options_json();
        let (v, hits) = apply_option_batch("set-option-stock", &before, "존재하지않음", "", 99);
        assert_eq!(hits, 0);
        assert_eq!(v, parse_options(&before));

        // 옵션이 아예 없는 원본도 안전하다
        for raw in ["", "{}", "not json", "[]"] {
            let (v, hits) = apply_option_batch("rename-option", raw, "화이트", "아이보리", 0);
            assert_eq!(hits, 0, "{raw:?}");
            assert!(v.is_object(), "{raw:?}");
        }
    }
}

/// 일일 백업 키·보관 정책 (SYNC-008)
#[cfg(test)]
mod backup_key_tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    /// UT-P2-006 (SYNC-008): 같은 날은 항상 같은 키 하나이고,
    /// 정리 대상은 8~15일 전 구간이라 최근 7일은 절대 지워지지 않는다.
    #[test]
    fn one_key_per_day_and_retention_covers_only_days_eight_to_fifteen() {
        // 하루 한 개 — 몇 번 호출해도 같은 키
        let today = day(2026, 7, 25);
        assert_eq!(daily_backup_key(today), daily_backup_key(today));
        assert!(daily_backup_key(today).ends_with("/sku-daily-20260725.db"));
        assert_ne!(daily_backup_key(today), daily_backup_key(day(2026, 7, 26)));

        let expired = expired_backup_keys(today);
        assert_eq!(expired.len(), 8, "8~15일 전 8개");
        assert_eq!(expired[0], daily_backup_key(day(2026, 7, 17)));
        assert_eq!(expired[7], daily_backup_key(day(2026, 7, 10)));

        // 최근 7일치는 정리 대상에 없다
        for back in 0..=7u64 {
            let keep = today.checked_sub_days(chrono::Days::new(back)).unwrap();
            assert!(
                !expired.contains(&daily_backup_key(keep)),
                "{back}일 전 백업은 남아야 한다"
            );
        }

        // 월·연 경계에서도 날짜 계산이 정확하다
        let new_year = day(2026, 1, 3);
        let expired = expired_backup_keys(new_year);
        assert_eq!(expired[0], daily_backup_key(day(2025, 12, 26)));
        assert_eq!(expired[7], daily_backup_key(day(2025, 12, 19)));

        // 윤년 2월 경계
        let leap = day(2028, 3, 1);
        let expired = expired_backup_keys(leap);
        assert_eq!(expired[0], daily_backup_key(day(2028, 2, 22)));
        assert_eq!(expired[7], daily_backup_key(day(2028, 2, 15)));

        // 키 형식은 백업 폴더 아래로 고정된다
        for key in expired_backup_keys(today) {
            assert!(key.starts_with(cloudflare::KEY_DB_BACKUPS));
            assert!(key.ends_with(".db"));
        }
    }
}
