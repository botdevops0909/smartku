# Chrome 상품 수집 브리지 (Browser Bridge)

> 로컬 데스크톱 앱(Tauri) ↔ Chrome 확장 프로그램을 잇는 인증된 WebSocket 브리지.
> 활성 소싱처인 Amazon(구매대행)·네이버(리셀) 상품 상세 페이지를 브라우저에서 파싱해 앱의 "원본상품(master_products)"으로 가져온다. 도매매(위탁)는 앱 OpenAPI 경로를 사용한다.

관련 파일
- `src-tauri/src/browser_bridge.rs` — WebSocket 서버, origin/토큰 검증, DB 저장
- `src-tauri/src/lib.rs` — Tauri 커맨드(`browser_bridge_config`, `browser_collect_active_tab`, `browser_control`), 부팅 시 토큰 발급/브리지 기동
- `browser-extension/` — Chrome 확장 (MV3): `manifest.json`, `service-worker.js`, `collector.js`, `popup.{html,js,css}`
- `dist/index.html` — 앱 설정 화면의 "Chrome 상품 수집 브리지" UI

---

## 1. 개요

이 기능은 활성 소싱 정책에 따라 **Amazon 구매대행**과 **네이버 쇼핑·스마트스토어 리셀** 상품을 사용자가 브라우저에서 실제로 보고 있는 페이지 그대로 가져온다. 도매매 위탁은 앱의 OpenAPI 수집 화면을 사용한다.

동작 요약:

1. 사용자가 Chrome에서 Amazon 또는 네이버 상품 상세 페이지를 연다.
2. 확장 팝업(또는 앱 원본상품 화면의 해당 소싱처 버튼)에서 "현재 상품 수집"을 누른다.
3. `service-worker.js`가 활성 탭 호스트를 검사한 뒤 `collector.js`가 페이지를 끝까지 자동 스크롤하며 제목·가격·재고·이미지·옵션·상세이미지·키워드를 추출한다.
4. 추출 결과가 로컬 WebSocket(`ws://127.0.0.1:18765`)을 통해 데스크톱 앱으로 전달된다.
5. Rust 저장 계층이 source와 URL 호스트를 다시 검사하고 Amazon은 `구매대행`, 네이버는 `리셀`로 SQLite `master_products`에 저장한다.

`collector.js`의 다른 쇼핑몰 파서는 호환성과 향후 정책 전환을 위해 보존한다. 다만 상품 수집 진입점과 저장 계층의 이중 가드로 활성 경로에서는 실행·저장되지 않는다. 확장의 스마트스토어·쿠팡 주문 수집을 유지하기 위해 `<all_urls>` 권한과 content script 범위는 축소하지 않는다.

---

## 2. 아키텍처

### 구성요소

```
┌─────────────────────────── Chrome ───────────────────────────┐
│                                                              │
│   popup.html/js/css  ──(chrome.runtime message)──┐           │
│   (사용자 UI: 수집/저장/연결설정)                   │           │
│                                                   ▼           │
│                                          service-worker.js    │
│                                          (MV3 백그라운드,       │
│                                           WebSocket 클라이언트) │
│                                                   ▲           │
│   collector.js  ──(chrome.tabs.sendMessage)───────┘           │
│   (모든 페이지에 주입되는 content script,                        │
│    실제 DOM/네트워크/JSON 파싱)                                 │
│                                                   │           │
└───────────────────────────────────────────────── │ ──────────┘
                                                    │
                          ws://127.0.0.1:18765 (loopback WebSocket)
                                                    │
┌────────────────────────── Tauri 앱 ────────────── │ ──────────┐
│                                                   ▼           │
│   browser_bridge.rs                                           │
│   ├─ TcpListener 127.0.0.1:18765                              │
│   ├─ accept_hdr_async: Origin 화이트리스트 검증                 │
│   ├─ Hello/PairRequest: 토큰 검증 / 자동 페어링                 │
│   └─ CollectionResult → save_collected_product()             │
│                              │                                │
│   AppState(Mutex<rusqlite>) │  master_products 테이블          │
│                              ▼                                │
│   Tauri Event ── "browser-bridge-status" / "browser-product-collected" │
│                              │                                │
│   dist/index.html  ◄─────────┘  (연결 개수 표시, 목록 갱신)      │
└──────────────────────────────────────────────────────────────┘
```

- **collector.js**: `manifest.json`의 `content_scripts`로 `<all_urls>`에 `document_idle` 시점 주입. 페이지 파싱 담당. 소켓은 직접 만지지 않고 chrome 메시지로 결과만 반환.
- **service-worker.js**: MV3 백그라운드. 유일하게 WebSocket을 소유. 팝업/컨텐트 스크립트와 앱 사이의 중계자.
- **popup**: 사용자 UI. 연결 상태 표시, 수집·미리보기·저장 버튼, 연결 설정(엔드포인트/토큰) 입력.
- **browser_bridge.rs**: 로컬 WebSocket 서버 + DB 저장.

### 연결 흐름 (토큰 발급 → 확장 연결 → origin/토큰 검증)

1. **토큰 발급 (앱 부팅 시)** — `lib.rs` setup에서 `settings.browser_bridge_token`이 비어 있으면 `BrowserBridge::generate_token()`으로 64자리 hex 토큰(SHA256(`timestamp_nanos:pid:browser-bridge`))을 생성해 설정에 저장한다. 이후 `BrowserBridge`를 Tauri state로 등록하고 `browser_bridge::start()`로 `127.0.0.1:18765` 리스너를 띄운다.
2. **엔드포인트/토큰 노출** — 앱 설정 화면(`dist/index.html`)이 `browser_bridge_config` 커맨드를 호출해 엔드포인트(`ws://127.0.0.1:18765`)와 토큰, 현재 연결 개수를 읽어 읽기 전용 입력창에 표시한다. 사용자는 이를 복사해 확장 팝업에 붙여넣을 수 있다.
3. **확장 연결** — 확장은 앱 설치/시작/팝업 조작 시 `connect()`로 WebSocket을 연다. 저장된 토큰이 있으면 첫 프레임으로 `{type:"hello", token}`, 없으면 `{type:"pair_request"}`를 보낸다. 연결이 끊기면 3초 간격으로 자동 재연결한다.
4. **Origin 검증 (WS 핸드셰이크 단계)** — `accept_hdr_async` 콜백에서 `Origin` 헤더가 고정 확장 ID(`chrome-extension://foecnangkahjbomojikoiecplnahbhpa`)이거나 `chrome-extension://`로 시작하면 허용, 아니면 `403 FORBIDDEN`. 일반 웹페이지 Origin(`https://…`)은 브라우저가 강제로 붙이므로 거부된다.
5. **토큰 검증 / 자동 페어링 (첫 메시지 단계)** —
   - `hello`의 토큰이 브리지 토큰과 일치 → 그대로 연결 승인.
   - `pair_request` 또는 토큰이 불일치하는 `hello` → "페어링 필요"로 간주하고 `{type:"pair_token", token}`으로 **실제 토큰을 돌려준 뒤** 연결을 승인한다. 확장은 이 토큰을 `chrome.storage.local`에 저장한다.
   - 첫 메시지가 `hello`/`pair_request` 어느 쪽도 아니면 `{type:"error"}`를 보내고 연결 종료.
6. **연결 확립** — 승인되면 `connected` 카운터를 +1 하고 확장에 `{type:"ready"}`를 보낸다. 앱은 `browser-bridge-status` 이벤트로 프론트에 연결 개수를 알린다.

### 포트 / 보안 경계

| 항목 | 값 / 방식 |
|---|---|
| 바인딩 | `TcpListener::bind(("127.0.0.1", 18765))` — **loopback 전용**, 외부 네트워크 미개방 |
| Origin 화이트리스트 | `chrome-extension://<고정ID>` 또는 임의의 `chrome-extension://…` |
| 토큰 | 64자 hex, 앱 부팅 시 1회 발급, 설정 파일에 저장 |
| 확장 ID 고정 | `manifest.json`의 `key`(공개키)로 확장 ID를 `foecnangkahjbomojikoiecplnahbhpa`로 고정 |
| 이미지 URL 검증 | 저장 시 `http`/`https` 스킴만 허용(`reqwest::Url::parse`) |
| 활성 상품 소스 검증 | 확장: Amazon·네이버 호스트만 허용. Rust: `source` 문자열과 실제 URL 호스트 일치 여부 재검증 |
| 상품 유형 | Amazon=`구매대행`, 네이버=`리셀`, 도매매 OpenAPI=`위탁` |

> ⚠️ 실제로는 토큰이 인증 경계로 거의 작동하지 않는다. 아래 6절 "제한/주의사항" 참고.

---

## 3. 메시지 프로토콜

JSON 텍스트 프레임. `type` 필드로 구분한다. (코드에서 실제 확인된 것만)

### 확장 → 앱

| type | 페이로드 | 처리 |
|---|---|---|
| `hello` | `{ token }` | 토큰 일치 시 연결 승인 |
| `pair_request` | (없음) | 페어링 요청 → 앱이 `pair_token` 회신 |
| `collection_result` | `{ request_id, product }` | `save_collected_product()`로 DB 저장, `collection_saved` 또는 `error` 회신 |
| `active_tab` | `{ tab }` | 앱이 `eprintln`으로 로깅만 함 |
| `error` | `{ message }` | 앱이 로깅만 함 |
| `pong` | (없음) | 무시 (keepalive) |

### 앱 → 확장

| type | 페이로드 | 의미 |
|---|---|---|
| `ready` | `{ message }` | 연결 성공 통지 |
| `pair_token` | `{ token }` | 발급/현재 토큰 전달 (확장이 저장) |
| `error` | `{ message, request_id? }` | 오류(형식 오류, 인증 실패, 저장 실패 등) |
| `collection_saved` | `{ request_id, master_id, sku }` | 저장 성공, DB id·sku 반환 |
| `command` | `{ command, url? }` | 앱→탭 제어 명령 (아래) |

### `command`의 하위 명령 (앱 → 확장, service-worker가 실행)

| command | 동작 | 앱 측 진입점 |
|---|---|---|
| `collect_active_tab` | 활성 탭 수집 트리거 | `browser_collect_active_tab` 커맨드 |
| `reload_active_tab` | 활성 탭 새로고침 | `browser_control` 커맨드 |
| `navigate_active_tab` | 활성 탭을 `url`로 이동(http/https만) | `browser_control` 커맨드 |
| `get_active_tab` | 활성 탭 제목·URL을 `active_tab`으로 회신 | `browser_control` 커맨드 |

> `command`는 `broadcast::channel`로 연결된 **모든** 확장에 브로드캐스트된다.

### `product` 페이로드 (CollectionResult 내부)

`collector.js`의 `collect()`가 만들고 Rust `CollectedProduct`가 역직렬화한다. 실제 필드:

```jsonc
{
  "collection_mode": "new" | "update" | "price_stock",
  "source":    "네이버 쇼핑",        // 사이트 표시명(도메인 매핑)
  "url":       "https://…",         // 상품 URL
  "product_id":"12345",             // sku/productID/itemId/productNo 등에서 추출
  "title":     "상품명",
  "price":     19900,               // 정수(원). 콤마·기호 제거 후 반올림
  "currency":  "KRW",
  "stock":     -1,                  // -1 = 재고 불명(기존값 유지 sentinel)
  "image_url": "https://…",         // 대표 이미지
  "images":    ["https://…"],       // 후보 이미지 (앱에서 최대 10개)
  "detail_images": ["https://…"],   // 상세페이지 이미지 (앱에서 최대 100개)
  "keywords":  ["키워드"],           // 2~30자, 최대 20개
  "options":   { "groups": [ { "title": "색상", "items": [ { "value":"블랙", "price":0, "stock":0, "image":"" } ] } ] },
  "brand":     "브랜드",
  "manufacturer": "제조사",
  // 아래는 collector가 보내지만 Rust가 역직렬화하지 않아 무시됨:
  "detail_html": "...",             // (무시) 앱이 detail_images로 재구성
  "collection_stats": { … }         // (무시) 팝업 미리보기 표시에만 사용
}
```

---

## 4. 상품수집 흐름

### 4-1. 파싱 로직 (`collector.js`)

수집 버튼을 누르면 content script가 순서대로:

1. **`loadFullPage()`** — 지연 로딩 이미지·상세를 끌어내기 위해 페이지를 부드럽게 끝까지 스크롤(최대 80회, 높이가 3회 안정되면 종료)한 뒤 맨 위로 복귀.
2. **`networkProductStates()`** — `/products/{id}` 패턴에서 내부 상품 API(`/i/v1/products/{id}`, `/n/v2/products/{id}`)와, 이미 로드된 리소스 중 product/option/detail/catalog 관련 same-origin JSON을 **`fetch(url, { credentials: "include" })`** 로 다시 받아온다. → **사용자 로그인 세션(쿠키)을 그대로 재사용**해 내부 상품/옵션 API의 JSON을 확보한다.
3. **`collect()`** — 여러 소스를 교차 파싱:
   - `application/ld+json`의 Product 스키마(`jsonLdProduct`)
   - 임베디드 상태 객체(`__PRELOADED_STATE__`, `__NEXT_DATA__`, `__APOLLO_STATE__`, `application/json` 스크립트) — `walk()`로 최대 depth 12 재귀 탐색
   - 위 네트워크 상태 JSON
   - OpenGraph/Twitter/meta 태그, DOM `<img>`, `srcset`, 원본 HTML 정규식 매칭
   - 옵션: `<select>` DOM + 상태 객체의 `optionName/optionValue`, `option*` 경로 (그룹 최대 3, 항목 최대 100)
   - 대표 이미지: 상태 객체 representativeImage → ld → DOM 크기·위치 점수화(`visualMainImage`)
   - 상세이미지: `#INTRODUCE`, `.se-main-container`, `.product-detail` 등 + iframe 내부까지 → 이미지 URL만 뽑아 `images-only` div로 재구성
4. 결과 객체를 팝업/서비스워커로 반환. `collection_stats`(이미지·옵션·키워드 개수)를 함께 보내 미리보기에 표시.

### 4-2. 저장 로직 (`save_collected_product`, `browser_bridge.rs`)

1. `title`, `url` 비어 있으면 거부.
2. **SKU 생성** — `WEB-` + `SHA256("{source}:{identity}")`의 앞 16 hex. `identity`는 `product_id`(없으면 `url`). → 같은 사이트+상품ID면 동일 SKU로 중복 판정.
3. **이미지 정리** — 유효 http(s) URL만, 대표 이미지를 배열 맨 앞으로. 후보 이미지 최대 10개, 상세이미지 최대 100개(중복 제거). 상세이미지는 `image_detail_html()`로 반응형 `<img>` 나열 HTML로 재구성(원본 페이지 HTML은 사용하지 않음).
4. **옵션** — `parse_options()`로 `naver`/`coupang` 마켓별 옵션 그룹으로 정규화.
5. **registration JSON** — source_url, source_site, brand, manufacturer, 추가이미지, 상세이미지, 키워드(naver/coupang 공용)를 담아 저장.
6. **collection_mode 분기** (SKU 존재 여부 기준):
   - `new` + 이미 존재 → 거부("이미 수집된 상품…")
   - `update`/`price_stock` + 없음 → 거부("기존에 수집된 상품이 없습니다…")
   - `price_stock` → 가격·재고만 UPDATE (price>0, stock>=0일 때만)
   - `update` → 전체 필드 UPDATE
   - 그 외(`new`) → INSERT
7. 저장 후 `master_products.id`, `sku` 반환. 앱은 `browser-product-collected` 이벤트를 emit → 프론트가 토스트 + 목록 새로고침.

### 4-3. 두 가지 트리거 경로

| 경로 | 트리거 | 저장 여부 |
|---|---|---|
| **확장 팝업** | 팝업 "현재 페이지 수집" → 미리보기 → "앱에 저장" | ✅ 저장됨 (`save_collection` → `collection_result`) |
| **앱 설정 화면 / 헤더 버튼** | `browser_collect_active_tab` → `command:collect_active_tab` 브로드캐스트 | ⚠️ **저장 안 됨** (아래 6절 참고) |

`master_products`는 앱의 원본상품 저장소로, 이후 네이버 스마트스토어·쿠팡 등으로의 업로드 파이프라인(`master_uploads`)의 입력이 된다. 즉 브라우저 수집 → 원본상품 → 마켓 재등록으로 이어진다.

---

## 5. 활용 가능성 (코드 근거 기반)

이 브리지는 "브라우저 세션을 가진 범용 스크래핑 채널"이라서, 현재 상품 수집 외에도 다음이 **코드 구조상 가능**하다.

1. **API 없는 마켓의 상품/옵션 수집 (이미 구현)** — `collector.js`는 특정 마켓 전용이 아니라 ld+json·상태객체·DOM·내부 API를 범용 교차 파싱한다. `SITE_NAMES`에 없는 사이트도 도메인명 그대로 `source`로 저장되어 동작한다. 새 마켓 대응 비용이 낮다.
2. **로그인 세션 재활용 (이미 구현)** — `networkProductStates()`가 `credentials:"include"`로 same-origin 내부 API를 호출한다. 이 방식이면 판매자 로그인/회원 전용 가격·재고·옵션 등 **비공개 API 응답**도 사용자 세션으로 가져올 수 있다. 같은 원리를 **주문 내역·정산·문의 등 판매자 백오피스 페이지** 수집으로 확장할 여지가 있다(현재는 상품만 파싱).
3. **앱 주도 브라우저 원격 제어 (부분 구현, UI 미노출)** — `browser_control` 커맨드와 service-worker가 `reload_active_tab`/`navigate_active_tab`/`get_active_tab`을 이미 처리한다. 앱이 특정 상품 URL로 탭을 이동시키고(`navigate_active_tab`) 곧바로 수집을 트리거하는 **반자동 크롤링**을 붙이면, 사용자가 매번 페이지를 열지 않아도 URL 목록 기반 일괄 수집이 가능하다.
4. **활성 탭 컨텍스트 인지** — `get_active_tab` → `active_tab` 응답으로 현재 보고 있는 상품 페이지를 앱이 인지할 수 있다(현재는 로깅만). "지금 보는 상품 바로 등록" 같은 UX로 확장 가능.
5. **가격·재고 모니터링** — `price_stock` 모드가 이미 있으므로, 저장된 원본상품의 `source_url`을 주기적으로 재수집해 경쟁사/소싱처 가격·재고 변동 추적 파이프라인으로 발전시킬 수 있다.

> 위 확장은 모두 "사용자 브라우저에 확장이 설치·연결돼 있고, 사용자가 해당 사이트에 로그인돼 있다"는 전제에서만 성립한다. 서버측 대량 크롤링과는 성격이 다르다(1 사용자 1 브라우저 규모).

---

## 6. 제한 / 주의사항 (분석 중 발견한 특이사항 포함)

### 🔴 보안: 토큰 인증이 실질적으로 무력함 (자동 페어링 설계)

`browser_bridge.rs`의 `handle_connection`:

```rust
let needs_pairing = matches!(hello, Some(BrowserMessage::PairRequest))
    || matches!(hello, Some(BrowserMessage::Hello { ref token }) if token != bridge.token());
let valid = needs_pairing
    || matches!(hello, Some(BrowserMessage::Hello { ref token }) if token == bridge.token());
```

- `pair_request`를 보내면 → **실제 토큰을 그대로 회신**(`pair_token`)하고 연결을 승인한다.
- **틀린 토큰**으로 `hello`를 보내도 `needs_pairing=true`가 되어 → 역시 실제 토큰을 회신하고 승인한다.
- 즉 `chrome-extension://` Origin만 붙일 수 있으면, 아무 토큰이나(또는 토큰 없이) 붙어도 **거부되지 않고 진짜 토큰까지 발급받는다.** 토큰은 "정품 확장 식별" 이상의 인증 경계로 작동하지 않는다.

**남은 실질 방어선은 두 가지뿐이다.** (1) loopback 전용 바인딩(원격 접속 불가), (2) Origin이 `chrome-extension://`여야 함(브라우저가 Origin을 강제하므로 일반 웹페이지 JS는 위조 불가).

**그럼에도 위험 표면:**
- **Origin 화이트리스트가 고정 ID를 강제하지 않는다.** `origin.starts_with("chrome-extension://")`이면 무조건 통과 → 사용자가 설치한 **다른 임의의 확장**이 `ws://127.0.0.1:18765`에 붙어 페어링하고 `collection_result`로 **임의의 상품 레코드를 DB에 주입**할 수 있다. `manifest.json`의 `key`로 확장 ID를 고정해 둔 의도가 서버 검증에서 살려지지 않는다.
- **로컬 네이티브 프로세스**는 Origin 헤더를 자유롭게 위조할 수 있으므로 `Origin: chrome-extension://foo`로 붙어 동일하게 토큰 탈취·DB 주입이 가능하다(단, 이는 이미 로컬 코드 실행 권한이 있는 경우).
- 완화안: Origin 검증에서 `starts_with` 분기를 제거해 **고정 ID만 허용**, 그리고 `pair_request`/토큰 불일치 시 **사용자 명시 승인(앱 UI에서 페어링 수락)** 후에만 토큰을 발급하도록 바꾸면 인증이 의미를 갖는다.

### 🟠 기능: 앱 주도 수집 경로가 저장되지 않음 (미완성/버그로 보임)

- 앱의 "현재 Chrome 탭 수집" 버튼(`dist/index.html`의 `btn-browser-collect`, 헤더 `btn-header-collector`)은 `browser_collect_active_tab` → `command:collect_active_tab`을 확장에 브로드캐스트한다.
- service-worker의 `handleBridgeMessage`는 `await collectActiveTab();`만 호출하고 **반환된 수집 결과를 소켓으로 되돌려 저장하지 않는다**(`sendCollection` 미호출). 반면 팝업 경로는 `save_collection` → `collection_result`로 정상 저장한다.
- 결과: 앱 버튼으로 수집을 눌러도 토스트는 "…저장됩니다"라고 뜨지만 **실제로 `master_products`에 저장되지 않는다.** 앱 주도 경로도 저장하려면 `collectActiveTab()` 결과를 `sendCollection()`으로 넘겨야 한다.
- 부수적으로 앱 주도 경로는 mode가 항상 `new`로 고정된다(팝업의 신규/업데이트/가격재고 선택이 반영되지 않음).

### 🟡 기타

- **`detail_html` 낭비** — `collector.js`가 상세 HTML(`detail_html`)을 만들어 보내지만 Rust `CollectedProduct`는 이 필드를 역직렬화하지 않는다. 앱은 `detail_images`만으로 상세 HTML을 다시 만든다(`image_detail_html`). 클라이언트가 만든 detail_html은 버려진다.
- **`active_tab`/`error` 메시지는 로깅만** — 확장이 보내는 활성 탭 정보와 오류는 `eprintln`으로 콘솔에만 남고 UI에 반영되지 않는다.
- **content script가 모든 사이트에 주입됨** — `content_scripts.matches: <all_urls>` + `host_permissions: <all_urls>`. 수집은 상품 상세에서만 의미 있지만 스크립트 자체는 전 사이트에 로드된다(리스너만 등록, 능동 파싱은 수집 트리거 시에만).
- **응답 타임아웃** — 확장은 저장 응답을 15초 대기 후 실패 처리. 상세페이지 자동 스크롤(`loadFullPage`)은 최대 ~20초 소요될 수 있어, 무거운 페이지에서는 팝업이 먼저 타임아웃날 여지가 있다.
- **stock = -1 sentinel** — 재고 불명 시 -1을 보내며 DB UPDATE에서 `>=0`일 때만 반영(기존값 유지). INSERT 시에는 `max(0)`으로 0 저장.
- **단일 사용자·단일 브라우저 규모** — 서버측 대량 크롤링이 아니라 사용자 브라우저에 의존하는 구조다.
