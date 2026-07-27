# 기여 안내

읽어 주셔서 감사합니다. 이 문서는 코드를 고치기 전에 알아야 할 것들을 정리합니다.

## 라이선스 동의

이 프로젝트는 [PolyForm Noncommercial License 1.0.0](LICENSE.md)입니다.
**상업적 이용이 허용되지 않습니다.** 저작권자는 나루(johunsang@gmail.com)입니다. PR을 보내면 기여한 코드도 같은 조건으로 배포되는 데 동의하는 것으로 봅니다.

## 시작하기

```bash
npm install
npm run dev                                          # 앱 실행
cargo test --manifest-path src-tauri/Cargo.toml --lib # Rust 테스트
npm run check:frontend                               # 프런트 테스트
```

프런트엔드는 번들러가 없습니다. `dist/index.html`을 직접 고치고 창을 새로고침하면 됩니다.

## 코드 구조에서 지켜야 할 것

### 1. 마켓 API를 부르기 전에 검증한다

필수값이 없으면 **HTTP 요청을 보내기 전에** 실패시킵니다. 각 어댑터의 `preflight_register` 같은
순수 함수가 그 역할을 합니다. 새 마켓 호출을 추가할 때도 같은 형태를 지켜 주세요.

```rust
// 좋음 — 네트워크 없이 검증되고 테스트 가능
pub fn preflight_register(creds: &Creds, listing: &NewListing) -> Result<(&str, &str), String>
```

### 2. 마켓 응답의 첫 결과를 그대로 믿지 않는다

네이버 상품 검색 API는 필터를 무시하고 전체 목록을 돌려주는 경우가 있습니다.
요청한 식별자를 실제로 가진 항목만 골라야 합니다 (`pick_origin_by_number` 참고).
이 규칙을 어기면 **엉뚱한 상품의 가격·재고·판매상태를 바꾸게 됩니다.**

### 3. 파괴적 작업은 미리보기 → 확인 2단계

일괄 변경·삭제·복원은 먼저 대상 건수와 샘플을 보여주고, 사용자가 확인한 뒤에만 실행합니다.
AI 비서의 일괄 명령은 `apply` 인자가 있을 때만 DB를 바꿉니다.

### 4. 주문 개인정보는 로컬에만 둔다

`orders` 테이블은 원격 스냅샷에서 항상 제거됩니다(`remote_snapshot`).
원격 동기화 경로를 건드릴 때 이 보장을 깨지 않도록 주의하세요.

### 5. 판정 로직은 I/O에서 분리한다

`AppHandle`이나 `reqwest`에 묶인 코드는 테스트할 수 없습니다.
결정 로직을 순수 함수로 떼어내고 커맨드는 그 함수를 호출하게 만드세요.
기존 예: `lease_decision`, `upload_gate`, `boot_apply_decision`, `handshake_decision`, `batch_set_sql`.

## 테스트

새 기능이나 버그 수정에는 테스트를 함께 보내 주세요.

- **단위 테스트**: 순수 함수는 정상·경계·실패 케이스를 모두 덮습니다.
- **DB 테스트**: `Connection::open_in_memory()` + `db::init_schema()`로 실제 스키마를 씁니다.
- **SQL 테스트**: 커맨드의 SQL을 복사하지 말고 상수/함수를 공유해 실제 코드를 검증하세요
  (`UPDATE_COLLECTED_SQL`이 그 예입니다).
- **실계정 테스트는 넣지 마세요.** 실제 마켓에 상품을 만드는 코드는 저장소에 두지 않습니다.

테스트와 요구사항의 대응은 [`docs/unit-test-inventory.md`](docs/unit-test-inventory.md)에 기록합니다.
기능을 추가하면 [`docs/functional-specification.md`](docs/functional-specification.md)에 요구사항 ID를 만들고
테스트를 연결해 주세요.

## 커밋·PR

- 커밋 메시지는 한국어로, `타입: 요약` 형식을 씁니다 (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`).
- PR에는 **무엇을 왜 바꿨는지**와 **어떻게 검증했는지**를 적어 주세요.
- 아래가 전부 통과해야 합니다.

```bash
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo check --manifest-path src-tauri/Cargo.toml
npm run check:frontend
```

## 보내지 말아야 할 것

- 실제 API 키, 토큰, 계정 정보, 전화번호, 이메일
- 특정 판매자 계정에 묶인 하드코딩 값 (카테고리 코드, 업체 ID 등)
- 특정 서비스의 서버 주소나 인프라 식별자
- 대용량 바이너리(이미지·영상)

커밋 전에 한 번 확인해 주세요.

```bash
git diff --staged | grep -nEi "api[_-]?key|secret|token|password|@gmail|@naver|010-[0-9]{4}"
```

## 버그 신고

재현 방법, 기대한 동작, 실제 동작, 그리고 가능하면 해당 마켓 API의 응답(민감정보 제거 후)을 함께 적어 주세요.
마켓 API는 문서와 실제 동작이 다른 경우가 많아 실제 응답이 큰 도움이 됩니다.
