use rusqlite::Connection;
use std::path::Path;

/// 스키마 리비전 — 스키마·마이그레이션이 바뀔 때마다 1씩 올린다.
/// PRAGMA user_version에 스탬프되어 ① 스키마 변경 첫 적용 전 자동 백업
/// ② 구버전 앱이 새 스키마 DB로 원격을 덮는 것(remote_snapshot 거부)을 가능하게 한다.
pub const SCHEMA_REVISION: i64 = 3;

fn db_user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0)
}

/// 이 DB가 앱보다 새 스키마인지 — 구버전 앱 실행 감지용 (원격 갱신 차단 근거)
pub fn schema_newer_than_app(conn: &Connection) -> bool {
    db_user_version(conn) > SCHEMA_REVISION
}

/// 로컬 DB 사본 — backups/ 폴더에 보관하고 최근 8개만 유지한다.
/// 마이그레이션 첫 적용 전·원격 스냅샷 적용 전의 안전핀.
pub fn backup_db_file(path: &Path, tag: &str) {
    if !path.is_file() {
        return;
    }
    let Some(parent) = path.parent() else { return };
    let dir = parent.join("backups");
    let _ = std::fs::create_dir_all(&dir);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("db");
    let name = format!("{}-{}-{}.db", stem, tag, stamp);
    if std::fs::copy(path, dir.join(&name)).is_ok() {
        eprintln!("[db-backup] {} 저장", name);
        if let Ok(read) = std::fs::read_dir(&dir) {
            let mut entries: Vec<_> = read
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().map_or(false, |x| x == "db"))
                .collect();
            entries.sort();
            while entries.len() > 8 {
                let _ = std::fs::remove_file(entries.remove(0));
            }
        }
    }
}

pub fn open(path: &Path) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 스키마가 바뀐 뒤의 첫 실행이면 마이그레이션 전에 사본을 남긴다 (마이그레이션 실수 대비)
    if path.is_file() {
        if let Ok(probe) = Connection::open(path) {
            if db_user_version(&probe) < SCHEMA_REVISION {
                drop(probe);
                backup_db_file(path, &format!("pre-migrate-r{}", SCHEMA_REVISION));
            }
        }
    }
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    init_schema(&conn)?;
    Ok(conn)
}

/// 스키마 생성 + 마이그레이션 (파일/메모리 커넥션 공용, 멱등)
pub fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;

         CREATE TABLE IF NOT EXISTS businesses (
             id      INTEGER PRIMARY KEY AUTOINCREMENT,
             name    TEXT NOT NULL,
             biz_no  TEXT NOT NULL DEFAULT ''
         );

         CREATE TABLE IF NOT EXISTS accounts (
             id           INTEGER PRIMARY KEY AUTOINCREMENT,
             business_id  INTEGER NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
             market       TEXT NOT NULL,
             label        TEXT NOT NULL,
             credentials  TEXT NOT NULL DEFAULT '{}',
             connected    INTEGER NOT NULL DEFAULT 0
         );

         CREATE TABLE IF NOT EXISTS products (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id  INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             name        TEXT NOT NULL,
             sku         TEXT NOT NULL,
             price       INTEGER NOT NULL,
             stock       INTEGER NOT NULL,
             status      TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS orders (
             id          INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id  INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             order_no    TEXT NOT NULL,
             product     TEXT NOT NULL,
             qty         INTEGER NOT NULL,
             amount      INTEGER NOT NULL,
             buyer       TEXT NOT NULL,
             status      TEXT NOT NULL,
             date        TEXT NOT NULL,
             UNIQUE(account_id, order_no)
         );

         -- 정산 내역 (엑셀/API로 수집). 마켓 정산 엑셀 1행 = 1 레코드. 기간 제한 없음.
         CREATE TABLE IF NOT EXISTS settlements (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id    INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             settle_no     TEXT NOT NULL,   -- 정산 식별자(정산번호 또는 주문번호+정산일 해시)
             order_no      TEXT NOT NULL DEFAULT '',
             product       TEXT NOT NULL DEFAULT '',
             sales_amount  INTEGER NOT NULL DEFAULT 0,  -- 매출/결제금액
             fee           INTEGER NOT NULL DEFAULT 0,  -- 수수료 합계
             settle_amount INTEGER NOT NULL DEFAULT 0,  -- 실제 정산(지급) 금액
             status        TEXT NOT NULL DEFAULT '',    -- 정산예정 | 정산완료 등
             settle_date   TEXT NOT NULL DEFAULT '',    -- 정산(예정/완료)일 YYYY-MM-DD
             UNIQUE(account_id, settle_no)
         );

         CREATE UNIQUE INDEX IF NOT EXISTS idx_products_account_sku
             ON products(account_id, sku);

         CREATE TABLE IF NOT EXISTS keywords (
             id       INTEGER PRIMARY KEY AUTOINCREMENT,
             seed     TEXT NOT NULL,
             keyword  TEXT NOT NULL,
             source   TEXT NOT NULL,
             UNIQUE(seed, keyword, source)
         );

         -- 카테고리 세트: 대표이름 하나로 전 마켓 카테고리 코드를 묶어 재사용 (레거시 쿠대 MyCategory)
         CREATE TABLE IF NOT EXISTS category_sets (
             id                    INTEGER PRIMARY KEY AUTOINCREMENT,
             name                  TEXT NOT NULL UNIQUE,
             naver_category_id     TEXT NOT NULL DEFAULT '',
             coupang_category_code TEXT NOT NULL DEFAULT '',
             elevenst_category_no  TEXT NOT NULL DEFAULT ''
         );

         -- CS 문의: 마켓에서 수집한 상품문의/고객문의 (앱에서 바로 답변 등록)
         CREATE TABLE IF NOT EXISTS inquiries (
             id           INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id   INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             inquiry_id   TEXT NOT NULL,
             kind         TEXT NOT NULL DEFAULT '',
             product_name TEXT NOT NULL DEFAULT '',
             title        TEXT NOT NULL DEFAULT '',
             question     TEXT NOT NULL DEFAULT '',
             asked_at     TEXT NOT NULL DEFAULT '',
             answered     INTEGER NOT NULL DEFAULT 0,
             answer       TEXT NOT NULL DEFAULT '',
             customer     TEXT NOT NULL DEFAULT '',
             UNIQUE(account_id, inquiry_id)
         );

         -- 검색 키워드 라이브러리: 카테고리별 키워드 묶음 — 편집 화면에서 골라 바로 입력
         CREATE TABLE IF NOT EXISTS keyword_sets (
             id                    INTEGER PRIMARY KEY AUTOINCREMENT,
             name                  TEXT NOT NULL UNIQUE,
             naver_category_id     TEXT NOT NULL DEFAULT '',
             coupang_category_code TEXT NOT NULL DEFAULT '',
             category_label        TEXT NOT NULL DEFAULT '',
             naver_keywords        TEXT NOT NULL DEFAULT '',
             coupang_keywords      TEXT NOT NULL DEFAULT ''
         );

         -- 마켓 카테고리 원본과 네이버↔쿠팡 연결표는 개인 DB에 저장한다.
         CREATE TABLE IF NOT EXISTS market_categories (
             market    TEXT NOT NULL,
             code      TEXT NOT NULL,
             name      TEXT NOT NULL,
             full_name TEXT NOT NULL,
             leaf      INTEGER NOT NULL DEFAULT 1,
             PRIMARY KEY (market, code)
         );
         CREATE TABLE IF NOT EXISTS category_links (
             naver_code    TEXT NOT NULL DEFAULT '',
             coupang_code  TEXT NOT NULL DEFAULT '',
             elevenst_code TEXT NOT NULL DEFAULT '',
             name          TEXT NOT NULL DEFAULT '',
             naver_full    TEXT NOT NULL DEFAULT '',
             coupang_full  TEXT NOT NULL DEFAULT '',
             elevenst_full TEXT NOT NULL DEFAULT '',
             UNIQUE (naver_code, coupang_code)
         );
         CREATE TABLE IF NOT EXISTS category_meta (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         ",
    )
    .map_err(|e| e.to_string())?;

    // 원본 상품(마스터): 마켓 상품을 가져와 보관하고, 여러 마켓 계정으로 뿌리는 기준 데이터
    let _ = conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS master_products (
             id            INTEGER PRIMARY KEY AUTOINCREMENT,
             name          TEXT NOT NULL,
             sku           TEXT NOT NULL UNIQUE,
             price         INTEGER NOT NULL,
             stock         INTEGER NOT NULL,
             image_url     TEXT NOT NULL DEFAULT '',
             detail_html   TEXT NOT NULL DEFAULT '',
             options       TEXT NOT NULL DEFAULT '{}',
             registration  TEXT NOT NULL DEFAULT '{}',
             source_market TEXT NOT NULL DEFAULT '',   -- 어느 마켓에서 가져왔는지
             source_sku    TEXT NOT NULL DEFAULT '',
             created_at    TEXT NOT NULL DEFAULT ''    -- 등록·수집 일시(트리거로 채움) — AI 비서 날짜별 조회용
         );
         -- 보관함 파일명 → 발급된 공개 URL 전역 캐시 (R2/네이버 공용)
         CREATE TABLE IF NOT EXISTS image_urls (
             name TEXT PRIMARY KEY,
             url  TEXT NOT NULL
         );
         -- 보관함 이미지 태그: AI 작업 시 지시문과 매칭해 참고 이미지를 고른다.
         CREATE TABLE IF NOT EXISTS image_tags (
             name TEXT PRIMARY KEY,
             tags TEXT NOT NULL DEFAULT '[]'
         );
         -- 원본 → 마켓 업로드 이력 (계정별 1건)
         CREATE TABLE IF NOT EXISTS master_uploads (
             master_id   INTEGER NOT NULL REFERENCES master_products(id) ON DELETE CASCADE,
             account_id  INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             market_sku  TEXT NOT NULL DEFAULT '',
             uploaded_at TEXT NOT NULL DEFAULT '',
             message     TEXT NOT NULL DEFAULT '',
             item_code   TEXT NOT NULL DEFAULT '', -- 승인 확인 후 저장하는 조작용 코드 (쿠팡 vendorItemId / 네이버 originProductNo)
             last_status    TEXT NOT NULL DEFAULT '', -- 마지막으로 확인/조작한 판매상태 (목록 표시용)
             last_status_at TEXT NOT NULL DEFAULT '',
             PRIMARY KEY (master_id, account_id)
         );
         -- 공통 상세 이미지 프레임: 배포 시 상세페이지 상단/하단에 자동으로 붙는 보관함 이미지
         -- scope: 'global'(ref_id=0) | 'business'(ref_id=business_id) | 'account'(ref_id=account_id)
         -- 적용 우선순위: account > business > global (상단/하단 각각 독립 폴백)
         CREATE TABLE IF NOT EXISTS detail_frames (
             scope         TEXT NOT NULL,
             ref_id        INTEGER NOT NULL DEFAULT 0,
             top_images    TEXT NOT NULL DEFAULT '[]',
             bottom_images TEXT NOT NULL DEFAULT '[]',
             PRIMARY KEY (scope, ref_id)
         );
         -- 상세페이지 외부 이미지 → 내 R2 복사본 URL 캐시 (같은 원본은 재업로드 안 함)
         CREATE TABLE IF NOT EXISTS mirrored_images (
             source_url TEXT PRIMARY KEY,
             url        TEXT NOT NULL
         );",
    );

    // 컬럼 추가 마이그레이션 (이미 존재하면 에러 무시)
    for stmt in [
        "ALTER TABLE products ADD COLUMN image_url TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE products ADD COLUMN detail_html TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE orders ADD COLUMN receiver TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE orders ADD COLUMN phone TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE orders ADD COLUMN address TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE orders ADD COLUMN memo TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE keywords ADD COLUMN rank INTEGER NOT NULL DEFAULT 0",
        // 옵션: {"title":"옵션","items":[{"value","price","stock","image"}]}
        "ALTER TABLE products ADD COLUMN options TEXT NOT NULL DEFAULT '{}'",
        "ALTER TABLE products ADD COLUMN registration TEXT NOT NULL DEFAULT '{}'",
        "ALTER TABLE category_links ADD COLUMN elevenst_code TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE category_links ADD COLUMN elevenst_full TEXT NOT NULL DEFAULT ''",
        // 로컬 이미지 기반 원본: ["파일명", ...] 최대 10장, 첫 장이 대표
        "ALTER TABLE master_products ADD COLUMN local_images TEXT NOT NULL DEFAULT '[]'",
        // 로컬 파일명 → 발급된 공개 URL 캐시: {"파일명": "https://..."}
        "ALTER TABLE master_products ADD COLUMN published_urls TEXT NOT NULL DEFAULT '{}'",
        // 상세페이지용 이미지: ["파일명", ...] — 배포 시 공개 URL <img> HTML로 자동 조립
        "ALTER TABLE master_products ADD COLUMN detail_images TEXT NOT NULL DEFAULT '[]'",
        // 승인 확인 후 저장하는 조작용 코드 (쿠팡 vendorItemId / 네이버 originProductNo)
        "ALTER TABLE master_uploads ADD COLUMN item_code TEXT NOT NULL DEFAULT ''",
        // 마지막으로 확인/조작한 판매상태 + 시각 (상태확인·판매중지/재개 시 갱신 — 목록 표시용)
        "ALTER TABLE master_uploads ADD COLUMN last_status TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE master_uploads ADD COLUMN last_status_at TEXT NOT NULL DEFAULT ''",
        // 판매 재고 연동 처리 여부 (신규 주문 1회만 차감 — 멱등)
        "ALTER TABLE orders ADD COLUMN stock_synced INTEGER NOT NULL DEFAULT 0",
        // 수집한 추가 이미지 URL 목록: ["https://...", ...] (대표 제외)
        "ALTER TABLE products ADD COLUMN images TEXT NOT NULL DEFAULT '[]'",
        // 상품별 상세 API 재조회 키 (네이버 originProductNo / 쿠팡 sellerProductId)
        "ALTER TABLE products ADD COLUMN origin_no TEXT NOT NULL DEFAULT ''",
        // 목록 우선 수집 뒤 사용자가 선택해 상세 API 보강을 마쳤는지 표시
        "ALTER TABLE products ADD COLUMN detail_fetched INTEGER NOT NULL DEFAULT 0",
        // 원본상품 생성 경로: manual | market_api | chrome_crawl
        "ALTER TABLE master_products ADD COLUMN source_type TEXT NOT NULL DEFAULT 'manual'",
        "ALTER TABLE master_products ADD COLUMN source_channel TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE master_products ADD COLUMN source_url TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE master_products ADD COLUMN source_account_id INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE master_products ADD COLUMN source_collected_at TEXT NOT NULL DEFAULT ''",
        // 쿠팡 노출상품ID (productId) — 상태확인 시 조회해 저장, 실제 상품 페이지 링크에 사용
        "ALTER TABLE master_uploads ADD COLUMN display_product_id TEXT NOT NULL DEFAULT ''",
        // 옵션 연결고리 — 조합 SKU ↔ 마켓 옵션 식별자(네이버 조합 id / 쿠팡 vendorItemId).
        // 마켓 쪽 옵션 변경 추적과 옵션 단위 조작(재고·가격)의 기준점이다.
        "CREATE TABLE IF NOT EXISTS master_option_links (
             master_id  INTEGER NOT NULL REFERENCES master_products(id) ON DELETE CASCADE,
             account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
             combo_sku  TEXT NOT NULL DEFAULT '',
             option_name TEXT NOT NULL DEFAULT '',
             market_option_id TEXT NOT NULL,
             price INTEGER NOT NULL DEFAULT -1,  -- 마지막 확인 추가금/판매가 (-1 = 미확인)
             stock INTEGER NOT NULL DEFAULT -1,  -- 마지막 확인 재고 (-1 = 미확인)
             last_seen_at TEXT NOT NULL DEFAULT (datetime('now','localtime')),
             PRIMARY KEY (master_id, account_id, market_option_id)
         )",
        // AI 설정 도우미 대화 로그 — CLI history 조회·RAG 컨텍스트 소스
        "CREATE TABLE IF NOT EXISTS assist_messages (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             role TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at TEXT NOT NULL DEFAULT (datetime('now','localtime'))
         )",
        // 초기 스냅샷 버전이 price/stock 없이 테이블을 만든 경우 보완 (멱등)
        "ALTER TABLE master_option_links ADD COLUMN price INTEGER NOT NULL DEFAULT -1",
        "ALTER TABLE master_option_links ADD COLUMN stock INTEGER NOT NULL DEFAULT -1",
        // 상품 정리용 메타 — 메모·작업 단계·즐겨찾기·사용자 정의 라벨(JSON 배열)
        "ALTER TABLE master_products ADD COLUMN memo TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE master_products ADD COLUMN stage TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE master_products ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE master_products ADD COLUMN labels TEXT NOT NULL DEFAULT '[]'",
        // 등록·수집 일시 — AI 비서의 "오늘/최근 등록한 상품" 날짜별 조회용
        "ALTER TABLE master_products ADD COLUMN created_at TEXT NOT NULL DEFAULT ''",
        // 새 원본상품이 어느 INSERT 경로로 들어와도 created_at을 자동으로 채운다(비어 있을 때만)
        "CREATE TRIGGER IF NOT EXISTS trg_master_created_at
             AFTER INSERT ON master_products
             WHEN NEW.created_at = '' OR NEW.created_at IS NULL
             BEGIN
                 UPDATE master_products SET created_at = datetime('now','localtime') WHERE id = NEW.id;
             END",
    ] {
        if let Err(e) = conn.execute(stmt, []) {
            let msg = e.to_string();
            // 멱등 재실행에서 정상적으로 나는 "이미 존재" 계열만 조용히 무시하고,
            // 그 외 실패는 로그로 드러내 스키마 드리프트를 조기에 잡는다
            if !msg.contains("duplicate column") && !msg.contains("already exists") {
                eprintln!(
                    "[db-migrate] 실패 ({}…): {}",
                    stmt.chars().take(60).collect::<String>(),
                    msg
                );
            }
        }
    }
    // created_at을 '날짜 소스'로만 결정론적으로 재도출한다(now() 미사용 → 멱등·자가정정, "오늘" 오염 방지).
    // 우선순위: ① 수집 일시(날짜 형식) → ② 자동생성 SKU(SKU-YYMMDD) → ③ 수동 SKU(M-YYMMDD). 어느 것도 없으면
    // ''로 두어 '최근 N일' 조회에서 정직하게 제외한다(진짜 등록일을 모르므로). 세션 중 신규 행은 트리거가 now로 채운다.
    // NOT NULL DEFAULT '' 이라 create_master_product 등 기존 INSERT가 created_at을 지정하지 않아도 안전.
    let _ = conn.execute(
        "UPDATE master_products SET created_at = CASE
             WHEN source_collected_at GLOB '20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]*' THEN source_collected_at
             WHEN sku LIKE 'SKU-%'
                  AND substr(sku,5,6) GLOB '[0-9][0-9][0-9][0-9][0-9][0-9]'
                  AND CAST(substr(sku,7,2) AS INTEGER) BETWEEN 1 AND 12
                  AND CAST(substr(sku,9,2) AS INTEGER) BETWEEN 1 AND 31
                  THEN '20'||substr(sku,5,2)||'-'||substr(sku,7,2)||'-'||substr(sku,9,2)||' 00:00:00'
             WHEN sku GLOB 'M[0-9][0-9][0-9][0-9][0-9][0-9]*'
                  AND CAST(substr(sku,4,2) AS INTEGER) BETWEEN 1 AND 12
                  AND CAST(substr(sku,6,2) AS INTEGER) BETWEEN 1 AND 31
                  THEN '20'||substr(sku,2,2)||'-'||substr(sku,4,2)||'-'||substr(sku,6,2)||' 00:00:00'
             ELSE '' END",
        [],
    );
    // 기존 원본의 출처를 보수적으로 분류한다. WEB-* 및 source_url 보유 항목은 Chrome 수집,
    // 계정에 연결된 스마트스토어/쿠팡 원본은 API 내 상품, 나머지는 직접 생성으로 유지한다.
    let _ = conn.execute_batch(
        "UPDATE master_products SET
             source_type = CASE
                 -- API로 가져온 소싱처는 마켓 API로 분류 (도매매 등 — source_url이 있어도 크롬 수집 아님)
                 WHEN source_market IN ('스마트스토어','쿠팡','도매매') THEN 'market_api'
                 -- 크롬 확장 수집은 WEB- SKU로만 판정 (source_url 유무로 판정하지 않는다)
                 WHEN sku LIKE 'WEB-%' THEN 'chrome_crawl'
                 -- 그 외 명시 저장값 유지, 없으면 직접 생성
                 WHEN source_type IN ('market_api','chrome_crawl') THEN source_type
                 ELSE 'manual' END,
             source_channel = CASE WHEN source_channel = '' THEN source_market ELSE source_channel END,
             source_url = CASE WHEN source_url = '' THEN COALESCE(json_extract(registration, '$.source_url'), '') ELSE source_url END,
             source_account_id = CASE WHEN source_market IN ('스마트스토어','쿠팡')
                                      THEN COALESCE((SELECT account_id FROM master_uploads u WHERE u.master_id = master_products.id LIMIT 1), source_account_id)
                                      ELSE 0 END,
             source_collected_at = CASE WHEN source_collected_at = '' AND source_market != ''
                                        THEN datetime('now', 'localtime') ELSE source_collected_at END
         WHERE source_type IN ('manual','market_api','chrome_crawl');"
    );
    // 과거 상품수집이 쿠팡 sellerProductId를 vendorItemId 칸에 잘못 저장한 데이터 정리.
    // 쿠팡 조작 시에는 market_sku로 최신 vendorItemId를 다시 해석한다.
    let _ = conn.execute(
        "UPDATE master_uploads SET item_code = ''
         WHERE account_id IN (SELECT id FROM accounts WHERE market = '쿠팡')
           AND item_code IN (SELECT origin_no FROM products p WHERE p.account_id = master_uploads.account_id)",
        [],
    );

    // 쿠팡 sku 의미 변경 이관: externalVendorSku → sellerProductId(=origin_no).
    // 수집이 목록 API만 쓰게 되면서 새 수집은 sku=sellerProductId로 저장되므로,
    // 옛 sku로 남은 행은 ON CONFLICT(account_id, sku)를 못 타 재수집 시 중복 행이 생긴다.
    // master_uploads.market_sku가 products.sku를 값으로 참조하므로 반드시 먼저 이관하고,
    // 새 수집이 이미 만들어 둔 빈 중복 행(상세 미보강)은 지운 뒤 sku를 origin_no로 맞춘다.
    // 보강된 중복 행이 남아 있으면 그 쌍은 건드리지 않는다(데이터 보존 우선).
    let _ = conn.execute_batch(
        "UPDATE master_uploads SET market_sku = (
             SELECT p.origin_no FROM products p
             WHERE p.account_id = master_uploads.account_id AND p.sku = master_uploads.market_sku
               AND p.origin_no != '' AND p.sku != p.origin_no)
         WHERE account_id IN (SELECT id FROM accounts WHERE market = '쿠팡')
           AND EXISTS (SELECT 1 FROM products p
                       WHERE p.account_id = master_uploads.account_id AND p.sku = master_uploads.market_sku
                         AND p.origin_no != '' AND p.sku != p.origin_no);
         DELETE FROM products WHERE id IN (
             SELECT q.id FROM products p
             JOIN products q ON q.account_id = p.account_id AND q.sku = p.origin_no AND q.id != p.id
             WHERE p.account_id IN (SELECT id FROM accounts WHERE market = '쿠팡')
               AND p.origin_no != '' AND p.sku != p.origin_no
               AND q.detail_fetched = 0 AND q.detail_html = '');
         UPDATE products SET sku = origin_no
         WHERE account_id IN (SELECT id FROM accounts WHERE market = '쿠팡')
           AND origin_no != '' AND sku != origin_no
           AND NOT EXISTS (SELECT 1 FROM products q
                           WHERE q.account_id = products.account_id AND q.sku = products.origin_no
                             AND q.id != products.id);",
    );

    // 11번가 지원 종료 — 남아 있는 계정·주문·상품 흔적을 전부 정리 (매 시작 시, 없으면 no-op)
    let _ = conn.execute_batch(
        "DELETE FROM orders   WHERE account_id IN (SELECT id FROM accounts WHERE market = '11번가');
         DELETE FROM products WHERE account_id IN (SELECT id FROM accounts WHERE market = '11번가');
         DELETE FROM master_uploads WHERE account_id IN (SELECT id FROM accounts WHERE market = '11번가');
         DELETE FROM accounts WHERE market = '11번가';",
    );

    // 과거 버전이 시드한 '기본 사업자'가 손대지 않은 상태(자격증명·연동 없음, 샘플 상품/주문만)면 정리.
    // 사업자·계정은 마켓연동 화면에서 사용자가 직접 추가한다 (다중 사업자 × 다중 계정).
    let _ = conn.execute(
        "DELETE FROM businesses
         WHERE name = '기본 사업자' AND biz_no = ''
           AND NOT EXISTS (
               SELECT 1 FROM accounts a
               WHERE a.business_id = businesses.id
                 AND (a.credentials != '{}' OR a.connected != 0)
           )
           AND NOT EXISTS (
               SELECT 1 FROM products p JOIN accounts a ON a.id = p.account_id
               WHERE a.business_id = businesses.id
                 AND p.sku NOT IN ('EARP-001','TUMB-500','CBL-USBC2','TEE-OVR-M','TBRUSH-4','CARCH-01')
           )
           AND NOT EXISTS (
               SELECT 1 FROM orders o JOIN accounts a ON a.id = o.account_id
               WHERE a.business_id = businesses.id
                 AND o.order_no NOT IN ('20260710-0001','20260710-0002','20260709-0018','20260709-0011','20260708-0007','20260710-0003')
           )",
        [],
    );

    // 마이그레이션이 끝난 뒤 스키마 리비전을 스탬프한다. init_schema는 신규 open과
    // 원격 스냅샷 restore 후에도 호출되므로, 원격이 로컬을 덮어도 리비전이 유지된다.
    // 내리지는 않는다 — 새 스키마 DB를 구버전 앱이 열어도 user_version이 남아 가드가 작동.
    if db_user_version(conn) < SCHEMA_REVISION {
        let _ = conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_REVISION));
    }

    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_sets_upsert_by_name() {
        let dir = std::env::temp_dir().join(format!("dta_test_{}", std::process::id()));
        let path = dir.join("t.db");
        let conn = open(&path).expect("db open");
        let upsert = "INSERT INTO category_sets (name, naver_category_id, coupang_category_code, elevenst_category_no)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET
                 naver_category_id = ?2, coupang_category_code = ?3, elevenst_category_no = ?4";
        conn.execute(
            upsert,
            rusqlite::params!["생활용품", "50000123", "77777", "1001234"],
        )
        .unwrap();
        conn.execute(
            upsert,
            rusqlite::params!["생활용품", "50000999", "88888", "1005678"],
        )
        .unwrap();
        let (count, naver): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*), MAX(naver_category_id) FROM category_sets WHERE name='생활용품'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1, "같은 이름은 덮어써야 함");
        assert_eq!(naver, "50000999");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn schema_revision_stamped_and_guard_detects_newer_db() {
        let dir = std::env::temp_dir().join(format!("dta_rev_{}", std::process::id()));
        let path = dir.join("t.db");
        let conn = open(&path).expect("db open");
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_REVISION, "열기 후 리비전이 스탬프돼야 함");
        assert!(!schema_newer_than_app(&conn));
        conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_REVISION + 1))
            .unwrap();
        assert!(schema_newer_than_app(&conn), "미래 리비전 DB면 구버전 앱 가드가 켜져야 함");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn coupang_sku_migrates_to_seller_product_id() {
        let dir = std::env::temp_dir().join(format!("dta_sku_mig_{}", std::process::id()));
        let path = dir.join("t.db");
        {
            let conn = open(&path).expect("db open");
            conn.execute_batch(
                "INSERT INTO businesses (id, name) VALUES (1, '테스트');
                 INSERT INTO accounts (id, business_id, market, label) VALUES
                     (2, 1, '쿠팡', 'wing'), (3, 1, '스마트스토어', 'store');
                 -- 옛 형식: sku=externalVendorSku, origin_no=sellerProductId (상세 보강됨)
                 INSERT INTO products (id, account_id, name, sku, price, stock, status, origin_no, detail_fetched, detail_html)
                     VALUES (10, 2, '상품A', 'EXT-1', 1000, 5, '판매중', '111', 1, '<p>a</p>');
                 -- 옛 형식 + 새 수집이 만든 빈 중복 행이 이미 존재하는 쌍
                 INSERT INTO products (id, account_id, name, sku, price, stock, status, origin_no, detail_fetched, detail_html)
                     VALUES (11, 2, '상품B', 'EXT-2', 2000, 3, '판매중', '222', 1, '<p>b</p>'),
                            (12, 2, '상품B', '222',   0,    0, '판매중', '222', 0, '');
                 -- 네이버 상품은 건드리면 안 됨
                 INSERT INTO products (id, account_id, name, sku, price, stock, status, origin_no)
                     VALUES (13, 3, '네이버상품', 'NV-1', 3000, 9, '판매중', '999');
                 INSERT INTO master_products (id, name, sku, price, stock) VALUES (20, '원본A', 'M-1', 1000, 5);
                 INSERT INTO master_uploads (master_id, account_id, market_sku, uploaded_at)
                     VALUES (20, 2, 'EXT-1', '2026-07-01');",
            )
            .unwrap();
        }
        // 재오픈 시 시작 이관이 실행된다
        let conn = open(&path).expect("db reopen");
        let sku_a: String = conn
            .query_row("SELECT sku FROM products WHERE id=10", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sku_a, "111", "옛 sku는 origin_no로 이관돼야 함");
        let (b_count, b_html): (i64, String) = conn
            .query_row(
                "SELECT COUNT(*), MAX(detail_html) FROM products WHERE account_id=2 AND sku='222'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(b_count, 1, "빈 중복 행은 제거되고 하나만 남아야 함");
        assert_eq!(b_html, "<p>b</p>", "보강된 행이 살아남아야 함");
        let market_sku: String = conn
            .query_row("SELECT market_sku FROM master_uploads WHERE master_id=20", [], |r| r.get(0))
            .unwrap();
        assert_eq!(market_sku, "111", "업로드 연결도 새 sku로 따라와야 함");
        let naver_sku: String = conn
            .query_row("SELECT sku FROM products WHERE id=13", [], |r| r.get(0))
            .unwrap();
        assert_eq!(naver_sku, "NV-1", "쿠팡 외 마켓은 건드리지 않아야 함");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

        /// UT-P1-039 (AST-008): created_at은 빈 값일 때만 자동 기록되고,
    /// 백필은 날짜 소스에서만 결정론적으로 도출되며 몇 번 실행해도 결과가 같다.
    #[test]
    fn created_at_is_filled_by_trigger_and_backfilled_deterministically() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        // 1) 트리거 — created_at 없이 넣으면 자동으로 채워진다
        conn.execute(
            "INSERT INTO master_products (name, sku, price, stock) VALUES ('신규', 'NEW-1', 1000, 1)",
            [],
        )
        .unwrap();
        let auto: String = conn
            .query_row("SELECT created_at FROM master_products WHERE sku='NEW-1'", [], |r| r.get(0))
            .unwrap();
        assert!(!auto.is_empty(), "트리거가 등록 일시를 채워야 한다");

        // 2) 값을 직접 지정하면 트리거가 덮지 않는다 (트리거는 빈 값일 때만 동작)
        conn.execute(
            "INSERT INTO master_products (name, sku, price, stock, created_at, source_collected_at)
             VALUES ('지정', 'SET-1', 1000, 1, '2026-01-02 03:04:05', '2026-01-02 03:04:05')",
            [],
        )
        .unwrap();
        let given: String = conn
            .query_row("SELECT created_at FROM master_products WHERE sku='SET-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(given, "2026-01-02 03:04:05");

        // 3) 백필 — 날짜 소스별로 도출된다
        let rows = [
            // (sku, source_collected_at, 기대 created_at)
            ("SKU-260715-A", "", "2026-07-15 00:00:00"),
            ("M260716", "", "2026-07-16 00:00:00"),
            ("WEB-abcdef", "2026-07-17 10:20:30", "2026-07-17 10:20:30"),
            // 날짜 소스가 없으면 지어내지 않고 빈 값으로 둔다
            ("PLAIN-1", "", ""),
            // 형식이 깨진 날짜도 근거로 쓰지 않는다
            ("SKU-269999-B", "", ""),
        ];
        for (sku, collected, _) in rows {
            conn.execute(
                "INSERT INTO master_products (name, sku, price, stock, created_at, source_collected_at)
                 VALUES ('백필', ?1, 1000, 1, '', ?2)",
                rusqlite::params![sku, collected],
            )
            .unwrap();
        }
        // 트리거가 채운 값을 지우고 백필만으로 판정한다
        conn.execute(
            "UPDATE master_products SET created_at='' WHERE name='백필'",
            [],
        )
        .unwrap();
        init_schema(&conn).unwrap(); // 백필 1회차

        let created_of = |sku: &str| -> String {
            conn.query_row(
                "SELECT created_at FROM master_products WHERE sku=?1",
                rusqlite::params![sku],
                |r| r.get(0),
            )
            .unwrap()
        };
        for (sku, _, expected) in rows {
            assert_eq!(created_of(sku), expected, "{sku}");
        }

        // 4) 백필은 멱등이고, 사용자가 지정한 값·날짜 소스를 훼손하지 않는다
        init_schema(&conn).unwrap(); // 백필 2회차
        for (sku, _, expected) in rows {
            assert_eq!(created_of(sku), expected, "{sku} (재실행)");
        }
        // 날짜 소스가 있는 행은 백필을 여러 번 돌려도 같은 값으로 재도출된다
        assert_eq!(created_of("SET-1"), "2026-01-02 03:04:05");
        let collected: String = conn
            .query_row(
                "SELECT source_collected_at FROM master_products WHERE sku='WEB-abcdef'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(collected, "2026-07-17 10:20:30", "날짜 소스는 그대로 남는다");
    }
}
