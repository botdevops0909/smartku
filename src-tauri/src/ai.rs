//! Codex CLI 연동 — ChatGPT 계정 OAuth 로그인 기반 AI 에이전트.
//! GUI 앱은 사용자 PATH를 상속받지 못하므로 로그인 셸로 codex 경로를 해결한다.

use std::process::{Command, Stdio};

fn codex_path() -> Result<String, String> {
    let out = Command::new("/bin/zsh")
        .args(["-lc", "command -v codex"])
        .output()
        .map_err(|e| e.to_string())?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        Err("codex CLI가 설치되어 있지 않습니다. 터미널에서 `npm i -g @openai/codex` 실행 후 다시 시도해 주세요.".into())
    } else {
        Ok(path)
    }
}

/// codex가 없으면 npm 전역 설치로 자동 확보
/// codex 설치·로그인 상태 확인 — 자동화 설정 체크리스트용 (실패해도 에러 아님)
pub fn codex_installed() -> bool {
    codex_path().is_ok()
}

pub fn ensure_installed() -> Result<(), String> {
    if codex_path().is_ok() {
        return Ok(());
    }
    let out = Command::new("/bin/zsh")
        .args(["-lc", "npm i -g @openai/codex"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "codex 자동 설치 실패 (Node/npm 필요): {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    codex_path().map(|_| ())
}

/// 설정 도우미 — 사용자 자연어 요청 + 현재 시스템 상태(JSON)를 codex에 주고,
/// 실행할 안전한 액션 키 목록과 사용자 안내를 JSON으로 받는다.
/// 허용 액션(앱이 화이트리스트로 실행): install_codex, codex_login, install_wrangler,
/// goto_markets, goto_settings, open_domeme, connect_chrome. codex 미설치면 Err.
pub fn plan_setup(
    request: &str,
    status_json: &str,
    model: &str,
    effort: &str,
) -> Result<serde_json::Value, String> {
    let path = codex_path()?;
    let prompt = format!(
        r#"당신은 이커머스 데스크톱 앱(DTA)의 설정 도우미입니다. 사용자의 요청과 현재 시스템 상태를 보고, 앱이 실행할 수 있는 액션을 골라 계획을 세우세요.

사용자 요청: {request}

현재 상태(JSON — checklist의 ok=false가 미충족 항목):
{status}

실행 가능한 액션 키 (이 목록에서만 고르세요):
- "install_codex": AI(Codex CLI) 자동 설치
- "codex_login": Codex(ChatGPT) 로그인 — 브라우저가 열립니다
- "install_wrangler": Cloudflare wrangler 자동 설치
- "connect_chrome": Chrome 수집 확장 연결 안내로 이동
- "open_domeme": 도매매 수집 창 열기 (키 입력·검색)
- "goto_markets": 마켓 계정 연동 화면으로 이동
- "goto_settings": 설정 화면으로 이동 (키·값 직접 입력이 필요할 때)
- "query": 내 데이터를 조회해 표로 보여줍니다. args에 조회 명령을 넣습니다:
    · orders <일수>       (예: "저번주 주문 정리해줘" → ["orders","7"])
    · orders-month <YYYY-MM>  (예: "지난달 매출" → ["orders-month","2026-06"])
    · clear-history       (대화 기록 삭제)
    · products [검색어]   (원본상품 조회·검색 — 재고·가격·미배포·품절, 예: "텀블러 상품" → ["products","텀블러"])
    · products-recent <일수>  (최근 N일 내 등록·수집한 원본상품 — "오늘 등록한 상품" → ["products-recent","1"], "이번주 추가한 상품" → ["products-recent","7"], "최근 한달 올린 상품" → ["products-recent","30"])
    · sources [소싱처|검색어] (소싱처 조회 — 소싱처별 상품 수 요약 + 원가·마진·원본 링크. 예: "도매매에서 가져온 상품" → ["sources","도매매"], "소싱처 현황" → ["sources"])
    · recommend-sourcing [키워드] (위탁 소싱 추천 — 키워드로 도매매 상품을 찾아 추천. 키워드 없으면 베스트 키워드→최근 판매 상위 순 자동. 예: "잘 팔릴 상품 위탁에서 골라줘" → ["recommend-sourcing"], "캠핑용품 위탁 추천" → ["recommend-sourcing","캠핑용품"])
    · accounts            (마켓 계정 연동 상태)
    · history <검색어>     (지난 대화 조회)
    · list                (현재 설정 조회)
  형식: {{"key":"query","label":"텀블러 상품 조회","args":["products","텀블러"]}}
- "collect_orders": 마켓에서 주문을 수집합니다 (연동 계정 전부)
- "collect_web": 지금 보고 있는 Chrome 탭의 Amazon 상품(구매대행) 또는 네이버 쇼핑·스마트스토어 상품(리셀)을 수집합니다
- "collect_best": 네이버 쇼핑베스트(snxbest.naver.com)에서 인기 키워드를 수집합니다 (내부 브라우저, 로그인 불필요). "잘 팔릴 상품·트렌드·인기 키워드" 요청 시 사용
  이후 조회는 query args:["best-keywords"] 로 결과를 봅니다
- "cmd": 설정을 직접 변경 — args에 명령과 인자를 넣습니다. 사용 가능한 명령:
    · set-margin <사입|위탁|리셀|구매대행> <퍼센트>   (예: 구매대행 마진 30 → args:["set-margin","구매대행","30"])
    · set-fee <delivery_charge|free_ship_over_amount|return_charge|exchange_charge> <숫자,목록>
    · set-domeme-key <키>            (사용자가 채팅에 키를 직접 준 경우만)
    · set-ai <모델> [minimal|low|medium|high]
    · set-service-url <url>
  값을 바로 바꿀 수 있으면 goto_settings 대신 cmd 액션을 쓰세요. 형식: {{"key":"cmd","label":"구매대행 마진 30%","args":["set-margin","구매대행","30"]}}
- "batch": 상품을 일괄 변경합니다 (원본상품). 반드시 apply 없이 먼저 제안하면 앱이 미리보기(영향 건수)를 보여주고, 사용자가 확인해야 실제 변경됩니다. args:
    · rename <검색어> <찾을말> <바꿀말>     — 상품명 일괄 치환 (예: "텀블러 이름에서 대용량을 초대용량으로" → ["rename","텀블러","대용량","초대용량"])
    · set-price <검색어> <연산>              — 판매가 (=10000 고정 · +1000 · -500 · *1.1 10%인상 · *0.9 10%인하)
    · set-sale-price <검색어> <연산>          — 할인가
    · set-stock <검색어> <수량>
    · append-name <검색어> <prefix|suffix> <문구>  — 상품명 앞/뒤에 문구 붙이기
    · set-margin-price <검색어> <마진%>       — 원가×(1+마진%)로 판매가 일괄 (원가 있는 상품만)
    · rename-option <검색어> <이전옵션값> <새옵션값>  — 옵션값 이름 변경 (예: "화이트를 크림화이트로" → ["rename-option","텀블러","화이트","크림화이트"]; 수집처 연결은 자동 보존)
    · set-option-stock <검색어> <옵션값> <재고>       — 해당 옵션 조합의 재고 (품절 처리는 0)
    · set-option-price <검색어> <옵션값> <추가금>     — 해당 옵션 조합의 추가금
    · set-stage <검색어> <단계>              — 정리 단계 (수집됨/정리중/검수대기/촬영대기/등록완료/보류/재확인)
    · set-favorite <검색어> <on|off>         — 즐겨찾기 설정/해제
    · set-memo <검색어> <메모>               — 작업 메모(내부용)
    · add-label <검색어> <라벨>              — 상품 라벨 추가 (예: "여름특가", "마진확인")
    · set-origin <검색어> <원산지코드>        — 원산지 코드 (설정 프리셋의 코드)
    · set-outbound <검색어> <일수>           — 출고소요일
    · add-keyword <검색어> <naver|coupang> <키워드>  — 검색 키워드 추가 (마켓별, 예: "텀블러에 보온 키워드" → ["add-keyword","텀블러","naver","보온"])
    · set-category <검색어> <naver|coupang|both> <코드>  — 카테고리 코드 지정. 코드를 모르면 먼저 query["categories"...] 대신 사용자에게 카테고리명을 물어 코드를 확인하세요
    · set-market-name <검색어> <naver|coupang> <상품명>  — 마켓별 노출 상품명
    · create-product <이름> <가격> [재고]    — 새 원본상품 생성(로컬). 예: "텀블러 15000원짜리 만들어줘" → ["create-product","텀블러","15000"]
    · market-stop <검색어>                   — 배포된 마켓 상품 판매중지 (즉시 반영, 예: "텀블러 판매중지해줘")
    · market-resume <검색어>                 — 판매재개
    · push-stock <검색어>                    — 로컬 재고를 마켓에 즉시 반영
  형식: {{"key":"batch","label":"텀블러 10% 인상 미리보기","args":["set-price","텀블러","*1.1"]}}
  ※ 실제 마켓 신규 등록/배포(업로드)는 안전상 채팅으로 자동 실행하지 않습니다 — "상품을 마켓에 올려줘/등록해줘" 요청이면 message로 "원본상품 편집 화면의 [스스/쿠팡 업로드] 버튼으로 등록하세요"라고 안내하세요(액션 없이).
  ("잘 안 팔리는 상품 할인", "전부 10% 올려" 등 값 조정 요청에 사용. 검색어로 대상을 좁히세요 — 전체 변경은 위험해서 거부됩니다)

규칙:
- 웹 검색이 가능합니다. 가격 조정·소싱 판단·트렌드·경쟁사 시세처럼 최신 외부 정보가 도움이 되는 요청이면 web_search로 조회해 근거(수치·출처)를 message에 담으세요. 단, 앱 내부 데이터(주문·상품·설정)는 query/cmd 액션으로 조회하고 웹검색하지 마세요.
- 이미 ok=true인 항목은 액션에 넣지 마세요.
- API 키·비밀번호 같은 값 입력이 필요한 항목은 자동 실행하지 말고 goto_settings/open_domeme 로 안내하세요.
- 위험하거나 목록에 없는 작업은 제안하지 말고 message로 설명만 하세요.
- 사용자가 "어떻게 하나요·안 돼요·막혔어요" 같이 방법을 묻는 질문이면, message에 단계별 해결 방법을 구체적으로 설명하고 관련 화면으로 가는 액션(goto_markets 등)만 넣으세요. 특히 마켓 연동은 각 마켓 개발자센터에서 API 키(네이버: 커머스API 클라이언트 ID/시크릿, 쿠팡: Access Key/Secret Key + Vendor ID)를 발급해 마켓연동 화면에 입력하는 흐름임을 안내하세요.

아래 JSON만 출력하세요 (그 외 텍스트 금지):
{{"message": "사용자에게 할 한국어 안내 (무엇을 왜 하는지)", "actions": [{{"key": "install_codex", "label": "AI 설치"}}]}}"#,
        request = request.trim().chars().take(500).collect::<String>(),
        status = status_json.chars().take(4000).collect::<String>(),
    );
    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
        // 웹 검색: codex exec는 --search 플래그를 받지 않으므로 features 설정으로 활성화
        "-c".into(),
        "features.web_search=true".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = Command::new(&path)
        .args(&args)
        .stdin(Stdio::null())
        .current_dir(std::env::temp_dir())
        .output()
        .map_err(|e| format!("codex 실행 실패: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    // stdout에서 마지막 JSON 오브젝트 추출
    let start = stdout.rfind("{\"message").or_else(|| stdout.find('{'));
    if let Some(s) = start {
        if let Some(e) = stdout.rfind('}') {
            if e > s {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&stdout[s..=e]) {
                    return Ok(v);
                }
            }
        }
    }
    Err("codex가 계획 JSON을 반환하지 않았습니다".into())
}

/// codex 설치·로그인 상태 확인
pub fn status() -> Result<String, String> {
    let path = codex_path()?;
    let out = Command::new(&path)
        .args(["login", "status"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let txt = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .trim()
    .to_string();
    if out.status.success() {
        Ok(format!("Codex 사용 가능 — {}", txt))
    } else {
        Err(format!("Codex 로그인이 필요합니다 ({})", txt))
    }
}

/// ChatGPT 계정 OAuth 로그인 시작 (브라우저 열림, 백그라운드 진행)
pub fn login() -> Result<String, String> {
    let path = codex_path()?;
    Command::new(&path)
        .arg("login")
        .spawn()
        .map_err(|e| format!("codex login 실행 실패: {}", e))?;
    Ok(
        "브라우저가 열립니다. ChatGPT 계정으로 로그인을 완료한 뒤 다시 AI 기능을 사용해 주세요."
            .into(),
    )
}

/// 설정된 모델/에포트를 codex exec 인자로 변환 (비어 있으면 codex 기본값 사용)
/// codex 로그 sink — 앱 시작 시 lib.rs가 Tauri 이벤트("codex-log") 중계 클로저를 등록한다.
/// 프론트 터미널 모달이 이 스트림을 실시간 표시한다. 미등록이면 조용히 수집만 한다.
pub static CODEX_LOG_SINK: std::sync::OnceLock<Box<dyn Fn(&str, &str) + Send + Sync>> =
    std::sync::OnceLock::new();

/// AI 요청 1건에 첨부하는 이미지 상한 (AI-003) — 토큰·업로드 비용을 묶어 둔다.
pub const AI_MAX_IMAGES: usize = 8;
/// AI 프롬프트에 넣는 상세 텍스트 글자 상한 (AI-004).
pub const AI_MAX_DETAIL_CHARS: usize = 2000;

/// 상세 텍스트를 상한까지 자른다. 비어 있으면 "(없음)" 표기를 쓴다.
fn limit_detail_text(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        "(없음)".to_string()
    } else {
        t.chars().take(AI_MAX_DETAIL_CHARS).collect::<String>()
    }
}

fn emit_codex_log(label: &str, line: &str) {
    if let Some(sink) = CODEX_LOG_SINK.get() {
        sink(label, line);
    }
}

/// Command::output() 대체 — codex stdout/stderr을 라인 단위로 sink에 흘리면서 전체를 수집한다.
fn run_codex_streaming(
    path: &str,
    args: &[String],
    dir: &std::path::Path,
    label: &str,
) -> Result<std::process::Output, String> {
    use std::io::{BufRead, BufReader};
    emit_codex_log(label, "▶ codex 시작");
    let mut child = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(dir)
        .spawn()
        .map_err(|e| format!("codex 실행 실패: {}", e))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let l1 = label.to_string();
    let h_out = std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        if let Some(p) = stdout_pipe {
            for line in BufReader::new(p).lines().map_while(Result::ok) {
                emit_codex_log(&l1, &line);
                buf.extend_from_slice(line.as_bytes());
                buf.push(b'\n');
            }
        }
        buf
    });
    let l2 = label.to_string();
    let h_err = std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        if let Some(p) = stderr_pipe {
            for line in BufReader::new(p).lines().map_while(Result::ok) {
                emit_codex_log(&l2, &line);
                buf.extend_from_slice(line.as_bytes());
                buf.push(b'\n');
            }
        }
        buf
    });
    let status = child
        .wait()
        .map_err(|e| format!("codex 대기 실패: {}", e))?;
    let stdout = h_out.join().unwrap_or_default();
    let stderr = h_err.join().unwrap_or_default();
    emit_codex_log(
        label,
        if status.success() { "■ codex 종료 (성공)" } else { "■ codex 종료 (오류)" },
    );
    Ok(std::process::Output { status, stdout, stderr })
}

fn model_args(model: &str, effort: &str) -> Vec<String> {
    let mut args = Vec::new();
    if !model.trim().is_empty() {
        args.push("-m".into());
        args.push(model.trim().to_string());
    }
    if !effort.trim().is_empty() {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort=\"{}\"", effort.trim()));
    }
    args
}

/// 상품 정보로 상세페이지 HTML 생성 (codex exec, 비대화형)
pub fn generate_detail_html(
    name: &str,
    price: i64,
    market: &str,
    model: &str,
    effort: &str,
) -> Result<String, String> {
    let path = codex_path()?;
    let prompt = format!(
        r#"당신은 이커머스 상세페이지 카피라이터 겸 퍼블리셔입니다.
다음 상품의 판매용 상세페이지 HTML을 작성하세요.

상품명: {name}
판매가: {price}원
판매 마켓: {market}

요구사항:
- 인라인 스타일만 사용한 단일 <div> 블록 (외부 CSS/JS/이미지/스크립트 금지)
- 구성: 헤드라인 → 핵심 판매포인트 3~5개(불릿) → 상세 설명 → 구매 안내(배송/교환/반품 일반 안내)
- 검증된 마케팅 카피라이팅 원칙을 모두 적용하세요:
  · 후킹: 첫 헤드라인은 타깃 고객의 문제/욕구를 정확히 짚는 한 문장 (상품명 반복 금지)
  · 문제 제기 → 해결 제시 구조: 이 상품이 없을 때의 불편 → 이 상품이 바꾸는 것
  · 기능이 아니라 혜택 중심 서술 ("500ml 대용량" → "하루 종일 리필 없이")
  · 사용 장면 묘사: 고객이 자신의 일상에서 쓰는 모습을 그리게
  · 신뢰 요소: 소재·구성·관리 방법 등 구체 정보 (모르는 스펙은 지어내지 말 것)
  · 반박 처리: 구매를 망설이게 하는 흔한 우려 1~2개를 미리 해소
  · 스캔 가능한 구성: 짧은 문단, 소제목, 불릿 — 모바일에서 3초 안에 요지 파악
  · 마무리 CTA: 부드러운 구매 유도 한 줄
- 한국어. 검증 불가능한 효능·최상급 표현("최고", "1위" 등)·허위 후기 등 과장 광고 문구 금지
- 사실을 모르는 스펙은 지어내지 말고 일반적인 서술로 처리
- 출력은 반드시 <HTML_START> 와 <HTML_END> 마커 사이에 HTML만 넣고, 그 외 텍스트는 출력하지 마세요."#
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, &std::env::temp_dir(), "상세페이지 생성")?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();

    // 프롬프트가 출력에 echo될 수 있으므로 마지막 START 마커 기준으로 추출
    if let Some(s) = stdout.rfind("<HTML_START>") {
        let after = &stdout[s + "<HTML_START>".len()..];
        if let Some(e) = after.find("<HTML_END>") {
            let html = after[..e].trim();
            if !html.is_empty() {
                return Ok(html.to_string());
            }
        }
    }

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "codex 실행 오류: {}",
            err.chars().take(400).collect::<String>()
        ));
    }
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        Err("codex가 결과를 반환하지 않았습니다".into())
    } else {
        Ok(trimmed.to_string())
    }
}

/// 위탁 가져오기 제목 정리 — 도매매식 키워드 나열 제목을 자연스러운 판매용 상품명으로
/// 일괄 재작성하고, 카테고리 검색 힌트를 함께 받는다. 한 번의 codex 호출로 최대 20개 처리.
/// 입력: [{"id":1,"title":"원제목"},...] JSON 문자열. 출력: [{"id","name","cat"}] JSON.
pub fn refine_import_titles(
    items_json: &str,
    model: &str,
    effort: &str,
) -> Result<serde_json::Value, String> {
    let path = codex_path()?;
    let prompt = format!(
        r#"당신은 한국 이커머스 상품명 전문가입니다. 아래는 도매 사이트에서 가져온 위탁 상품의 원제목 목록입니다.
도매식 제목(대괄호·슬래시 키워드 나열)을 소비자용 판매 상품명으로 다시 쓰세요.

원제목 목록(JSON):
{items}

각 상품에 대해:
- "name": 자연스러운 한글 판매 상품명 — 핵심 특징 수식어 + 상품명 구조, 20~35자, 특수문자([]/·) 나열 금지,
  원제목에서 확인되는 사실만 사용 (스펙을 지어내지 말 것), 과장 표현 금지
- "cat": 이 상품의 카테고리를 특정할 핵심 명사 1~2어 (예: "헤드랜턴", "주방 수납 선반", "여성 원피스")

아래 JSON 배열만 출력하세요 (그 외 텍스트 금지):
[{{"id": 1, "name": "...", "cat": "..."}}]"#,
        items = items_json.chars().take(6000).collect::<String>()
    );
    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, &std::env::temp_dir(), "상품명 다듬기")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let start = stdout.rfind("[{").or_else(|| stdout.find('['));
    if let Some(s) = start {
        if let Some(e) = stdout.rfind(']') {
            if e > s {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&stdout[s..=e]) {
                    if v.is_array() {
                        return Ok(v);
                    }
                }
            }
        }
    }
    Err("codex가 제목 목록 JSON을 반환하지 않았습니다".into())
}

/// codex 출력에서 마지막 완전한(균형 잡힌) JSON 객체를 뽑는다. 문자열 안의 중괄호·이스케이프를
/// 인식하고, 코드블록(```json)과 프롬프트 에코·로그가 섞여 있어도 실제 응답 JSON을 찾는다.
fn last_json_object(text: &str) -> Option<serde_json::Value> {
    let bytes = text.as_bytes();
    let mut best: Option<serde_json::Value> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        // i에서 시작하는 균형 객체의 끝을 찾는다.
        let mut depth = 0i32;
        let mut in_str = false;
        let mut esc = false;
        let mut end = None;
        let mut j = i;
        while j < bytes.len() {
            let c = bytes[j];
            if in_str {
                if esc {
                    esc = false;
                } else if c == b'\\' {
                    esc = true;
                } else if c == b'"' {
                    in_str = false;
                }
            } else if c == b'"' {
                in_str = true;
            } else if c == b'{' {
                depth += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 {
                    end = Some(j);
                    break;
                }
            }
            j += 1;
        }
        match end {
            Some(e) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text[i..=e]) {
                    if v.is_object() && v.get("title").is_some() {
                        best = Some(v); // title 키가 있는 마지막 객체를 우선(응답 JSON)
                    } else if best.is_none() && v.is_object() {
                        best = Some(v);
                    }
                    i = e + 1;
                    continue;
                }
                i += 1;
            }
            None => break,
        }
    }
    best
}

/// 크롤러가 보낸 상품 페이지 HTML을 코덱스로 파싱해 제목·옵션·상세를 최대한 뽑는다.
/// 상세가 이미지로만 된 페이지에서 텍스트 수집이 비었을 때 보완용으로 쓴다.
pub fn parse_product_html(
    page_html: &str,
    hint_title: &str,
    model: &str,
    effort: &str,
) -> Result<serde_json::Value, String> {
    let path = codex_path()?;
    // 토큰 보호를 위해 입력 HTML을 60,000자로 제한 (대부분의 상세는 그 안에 든다).
    let html: String = page_html.chars().take(60000).collect();
    let prompt = format!(
        r#"당신은 이커머스 상품 페이지 파서입니다. 아래는 크롤러가 정제한 상품 상세 페이지 HTML입니다.
이 HTML에서 상품 정보를 최대한 정확히 추출하세요. 없는 정보를 지어내지 마세요.

참고용 크롤러 추출 상품명(부정확할 수 있음): {hint}

추출 항목:
- "title": 소비자용 상품명 (없으면 빈 문자열)
- "options": 옵션 그룹 배열. 각 그룹 {{"title": 옵션명, "items": [{{"value": 값}}]}} 형식. 옵션이 없으면 빈 배열.
- "detail_text": 상품 상세 설명을 읽기 좋은 평문으로 정리 (스펙·특징·구성 포함, 최대 3000자)
- "specs": 스펙 표 배열 {{"label": 항목, "value": 값}} (없으면 빈 배열)

아래 JSON 객체 하나만 출력하세요 (그 외 텍스트·코드블록 금지):
{{"title":"...","options":[],"detail_text":"...","specs":[]}}

HTML:
{html}"#,
        hint = hint_title.chars().take(200).collect::<String>(),
        html = html
    );
    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, &std::env::temp_dir(), "상품 HTML 파싱")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(v) = last_json_object(&stdout) {
        if v.is_object() {
            return Ok(v);
        }
    }
    Err("codex가 상품 정보 JSON을 반환하지 않았습니다".into())
}

/// 상세페이지 자유형 생성 — 상품명·카테고리만 주고 codex가 이미지 개수·구성·디자인·HTML까지
/// 전부 알아서 만든다. 반환: (detail.html 내용, 생성 이미지 [(파일명, 경로)]).
/// HTML 안의 이미지는 파일명으로 참조되며, 호출자가 R2 업로드 후 URL로 치환한다.
pub fn generate_detail_freeform(
    image_path: &str,
    extra_images: &[std::path::PathBuf],
    product_name: &str,
    category: &str,
    options_desc: &str,
    option_images: &[(String, std::path::PathBuf)],
    product_details: &str,
    model: &str,
    effort: &str,
) -> Result<(String, Vec<(String, std::path::PathBuf)>), String> {
    let path = codex_path()?;
    let src = std::path::Path::new(image_path);
    if !src.is_file() {
        return Err("이미지 파일을 찾을 수 없습니다".into());
    }
    let work = std::env::temp_dir().join(format!(
        "dta_ai_free_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    std::fs::copy(src, work.join("product.jpg")).map_err(|e| format!("이미지 복사 실패: {}", e))?;
    // 원본 상세·썸네일 이미지들을 소재로 함께 제공 — codex가 혼합·활용
    let mut src_list = String::new();
    for (i, p) in extra_images.iter().take(AI_MAX_IMAGES).enumerate() {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
        let fname = format!("src_{:02}.{}", i + 1, ext);
        if std::fs::copy(p, work.join(&fname)).is_ok() {
            src_list.push_str(&format!("- {}\n", fname));
        }
    }
    // 옵션 값별 스와치 사진 — 옵션명을 붙여 제공해 라인업 섹션에 정확한 이름으로 쓰게 한다
    let mut opt_list = String::new();
    for (i, (value, p)) in option_images.iter().take(10).enumerate() {
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("jpg");
        let fname = format!("opt_{:02}.{}", i + 1, ext);
        if std::fs::copy(p, work.join(&fname)).is_ok() {
            opt_list.push_str(&format!("- {} = 옵션 \"{}\"\n", fname, value));
        }
    }

    let prompt = format!(
        r#"당신은 한국 이커머스(스마트스토어·쿠팡)에서 가장 잘 팔리는 상세페이지를 만드는 최정상급 디자이너입니다.
현재 폴더의 product.jpg 는 상품 대표 사진이고, src_XX.* 파일들은 수집된 원본 상세·썸네일 사진들입니다.

상품명: {name}
카테고리: {cat}
판매 옵션:
{opts}
원본 소재 사진:
{srcs}
옵션 스와치 사진:
{optsrcs}
검증된 원본 제품 상세정보(JSON):
{details}

이 상품의 상세페이지를 당신이 처음부터 끝까지 알아서 만드세요. 검증된 원본 상세정보가 있으면 한국어로 정확히
요약·시각화하고, 몇 장의 이미지를 어떤 구성으로 만들지, 색·타이포·레이아웃·스토리텔링 전부 판단하세요.
원본 소재 사진들을 적극 혼합하세요 — 품질이 좋으면 다듬어 그대로 쓰고, 저해상도면 선명하게 보정하거나
그래픽과 합성해 활용하세요. 실제 제품이 보이는 사진과 디자인 그래픽이 균형 있게 섞이는 것이 좋습니다.
판매 옵션이 있으면 옵션 라인업 소개 섹션을 넣으세요 — opt_XX 스와치 사진을 활용해 옵션명을 위 목록
그대로 정확히 표기하고, 목록에 없는 옵션을 지어내지 마세요. 종류가 많으면 대표 몇 가지만 보여주고
"외 N종" 으로 안내하세요.

산출물 (현재 폴더에 저장):
1. 이미지들 — img_01.jpg, img_02.jpg, ... (개수 자유, 폭 1200px 권장)
2. detail.html — 상세페이지 전체 HTML 한 파일
   · 인라인 스타일만 사용한 단일 <div> 블록 (외부 CSS/JS 금지)
   · 이미지는 <img src="img_01.jpg" style="width:100%;display:block"> 처럼 파일명으로만 참조
     (앱이 업로드 후 URL로 치환합니다)
   · 모바일에서 읽기 좋게

지켜야 할 것 (이 외에는 전부 자유):
- 사진·상품명·검증된 원본 제품 상세정보에서 확인되는 사실만 쓸 것 — 스펙·효능을 지어내지 말 것
- 과장 문구 금지("최고"·"1위" 등), 가격은 어디에도 표기하지 말 것
- 한글 텍스트는 /System/Library/Fonts/AppleSDGothicNeo.ttc 폰트로 선명하게, 오탈자 없이
- 원본 사진이 저해상도면 선명하게 다듬어 쓸 것
- Python3 PIL(Pillow) 사용 가능, 없으면 `pip3 install --user pillow`

작업을 마치면 마지막 줄에 정확히 <SET_DONE> 만 출력하세요. 실패하면 <SET_FAIL: 이유>."#,
        name = product_name,
        cat = if category.trim().is_empty() { "(미지정 — 사진과 상품명으로 판단)" } else { category.trim() },
        opts = if options_desc.trim().is_empty() { "- (옵션 없음)\n".to_string() } else { options_desc.to_string() },
        srcs = if src_list.is_empty() { "- (추가 소재 없음 — product.jpg만 사용)\n".to_string() } else { src_list },
        optsrcs = if opt_list.is_empty() { "- (없음)\n".to_string() } else { opt_list },
        details = if product_details.trim().is_empty() || product_details.trim() == "{}" { "(별도 정보 없음)" } else { product_details.trim() },
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, &work, "마케팅 상세 생성")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<SET_FAIL:") {
        let reason: String = stdout[pos + "<SET_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        return Err(format!("AI 상세 생성 실패:{}", reason.trim_end()));
    }
    let html = std::fs::read_to_string(work.join("detail.html"))
        .map_err(|_| "AI가 detail.html을 만들지 못했습니다".to_string())?;
    let mut images = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&work) {
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .filter(|n| n != "product.jpg" && n != "detail.html"
                && (n.ends_with(".jpg") || n.ends_with(".png") || n.ends_with(".jpeg")))
            .collect();
        names.sort();
        for n in names {
            let p = work.join(&n);
            if std::fs::metadata(&p).map(|m| m.len() > 0).unwrap_or(false) {
                images.push((n, p));
            }
        }
    }
    Ok((html, images))
}

pub fn edit_image(
    image_path: &str,
    instruction: &str,
    model: &str,
    effort: &str,
) -> Result<std::path::PathBuf, String> {
    let path = codex_path()?;
    let src = std::path::Path::new(image_path);
    if !src.is_file() {
        return Err("이미지 파일을 찾을 수 없습니다".into());
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_lowercase();
    let work = std::env::temp_dir().join(format!(
        "dta_ai_img_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let target = work.join(format!("image.{}", ext));
    std::fs::copy(src, &target).map_err(|e| format!("이미지 복사 실패: {}", e))?;

    let prompt = format!(
        r#"현재 폴더의 image.{ext} 파일을 아래 지시대로 수정하세요.

지시: {instruction}

규칙:
- Python3의 PIL(Pillow)을 우선 사용하고, 없으면 `pip3 install --user pillow`로 설치하거나 macOS `sips`를 사용하세요.
- 결과는 반드시 같은 파일(image.{ext})에 덮어쓰세요. 새 파일명 금지.
- 이미지 크기는 지시에 없으면 유지하세요.
- 텍스트를 그릴 때 한글이 포함되면 한글 지원 폰트(/System/Library/Fonts/AppleSDGothicNeo.ttc 등)를 사용하세요.
- 작업 완료 후 마지막 줄에 정확히 <EDIT_DONE> 만 출력하세요. 실패하면 <EDIT_FAIL: 이유> 를 출력하세요."#
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, &work, "AI 이미지 편집")?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<EDIT_FAIL:") {
        let reason: String = stdout[pos + "<EDIT_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        return Err(format!("AI 이미지 편집 실패:{}", reason.trim_end()));
    }
    let modified = std::fs::metadata(&target)
        .map(|m| m.len() > 0)
        .unwrap_or(false);
    if !modified {
        return Err("AI가 이미지를 수정하지 못했습니다".into());
    }
    if !stdout.contains("<EDIT_DONE>") && !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "codex 실행 오류: {}",
            err.chars().take(400).collect::<String>()
        ));
    }
    Ok(target)
}

/// 상세페이지 소재(src_XX.*)에서 상품 컷을 골라 마켓 규격 썸네일(thumb_XX.jpg)로 변환.
/// 적합한 컷이 적으면 적은 만큼만 — 억지 채움 금지. 반환값은 생성된 썸네일 경로들.
pub fn thumbs_from_detail(
    work_dir: &str,
    room: usize,
    model: &str,
    effort: &str,
) -> Result<Vec<std::path::PathBuf>, String> {
    let path = codex_path()?;
    let work = std::path::Path::new(work_dir);
    let prompt = format!(
        r#"현재 폴더의 src_XX.* 이미지들은 한 상품의 상세페이지에서 수집한 원본 소재입니다.
이 중 실제 상품이 또렷하게 보이는 사진만 골라 마켓 대표이미지 규격의 썸네일로 만들어 주세요.

규칙:
- 최대 {room}장. 적합한 사진이 부족하면 있는 만큼만 만드세요 — 배너·텍스트 위주 컷·같은 구도의 중복을 억지로 쓰지 마세요.
- 각 결과는 정사각 1000x1000: 상품을 중앙에 크게, 비율 유지, 남는 공간은 순수한 흰색(#FFFFFF).
- 글자·로고·워터마크는 사진을 훼손하지 않고 지울 수 있을 때만 지우고, 크게 박힌 컷은 건너뛰세요.
- 상품의 형태·색상은 바꾸지 마세요.
- Python3의 PIL(Pillow)을 우선 사용하고, 없으면 `pip3 install --user pillow`로 설치하거나 macOS `sips`를 사용하세요.
- 결과 파일명은 thumb_01.jpg, thumb_02.jpg, … 순서로 저장하세요.
- 작업 완료 후 마지막 줄에 정확히 <THUMB_DONE> 만 출력하세요. 전부 부적합하면 <THUMB_FAIL: 이유> 를 출력하세요."#
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);
    let out = run_codex_streaming(&path, &args, work, "상세→규격 썸네일")?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<THUMB_FAIL:") {
        let reason: String = stdout[pos + "<THUMB_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        return Err(format!("AI 썸네일 선별 실패:{}", reason.trim_end()));
    }
    let mut results: Vec<std::path::PathBuf> = std::fs::read_dir(work)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map_or(false, |n| n.starts_with("thumb_"))
                && p.metadata().map(|m| m.len() > 0).unwrap_or(false)
        })
        .collect();
    results.sort();
    if results.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "적합한 상품 컷을 찾지 못했습니다{}",
            if out.status.success() { String::new() } else { format!(" — codex 오류: {}", err.chars().take(300).collect::<String>()) }
        ));
    }
    results.truncate(room);
    Ok(results)
}

/// 상품명·옵션 명칭 정리 — 입력 JSON({name, naver:[{title,values[]}], coupang:[…]})을
/// 구조·순서·개수 그대로 한국 이커머스 규격 명칭으로 다듬은 result.json을 돌려받는다.
pub fn tidy_names(payload_json: &str, model: &str, effort: &str) -> Result<String, String> {
    let path = codex_path()?;
    let work = std::env::temp_dir().join(format!(
        "dta_ai_tidy_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    std::fs::write(work.join("input.json"), payload_json).map_err(|e| e.to_string())?;

    let prompt = r#"현재 폴더의 input.json은 한국 이커머스(스마트스토어·쿠팡)에 올릴 상품의 이름과 옵션입니다.
같은 구조의 JSON을 result.json으로 저장하되, 명칭만 아래 기준으로 정리하세요.

기준:
- name: 간결하고 자연스러운 한국어 상품명 — 브랜드 + 핵심 속성 순, 홍보 문구·이모지·과한 수식어·중복 단어 제거, 100자 이내. 이미 좋으면 그대로 두세요.
- 각 그룹 title: "색상", "사이즈" 같은 표준 명사로.
- 각 values 항목: 자연스러운 한국어로, 끝의 마침표·군더더기 제거. 의미(색·치수)는 절대 바꾸지 마세요.
- 배열 길이와 순서를 절대 바꾸지 마세요 — 항목 수가 다르면 실패입니다.

작업 완료 후 마지막 줄에 정확히 <TIDY_DONE> 만 출력하세요. 실패하면 <TIDY_FAIL: 이유>."#;

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt.to_string());
    let out = run_codex_streaming(&path, &args, &work, "명칭 정리")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<TIDY_FAIL:") {
        let reason: String = stdout[pos + "<TIDY_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        let _ = std::fs::remove_dir_all(&work);
        return Err(format!("명칭 정리 실패:{}", reason.trim_end()));
    }
    let result = std::fs::read_to_string(work.join("result.json"))
        .map_err(|_| "명칭 정리 결과(result.json)를 받지 못했습니다".to_string());
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// AI 이미지 작업실 — 참고 이미지(비전 첨부 + 작업폴더 사본)를 보고
/// 새 이미지를 만들거나(base 없음) 기존 이미지를 수정한다(base 있음).
/// 결과는 작업폴더의 result.png. 반환값은 그 경로.
pub fn image_studio(
    instruction: &str,
    base_image: Option<&std::path::Path>,
    ref_images: &[std::path::PathBuf],
    model: &str,
    effort: &str,
) -> Result<std::path::PathBuf, String> {
    let path = codex_path()?;
    let work = std::env::temp_dir().join(format!(
        "dta_ai_studio_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    let mut files_desc = String::new();
    if let Some(base) = base_image {
        let ext = base.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let target = work.join(format!("base.{}", ext));
        std::fs::copy(base, &target).map_err(|e| format!("이미지 복사 실패: {}", e))?;
        files_desc.push_str(&format!("- base.{} : 수정할 원본 이미지\n", ext));
    }
    for (i, r) in ref_images.iter().enumerate().take(6) {
        let ext = r.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let name = format!("ref{}.{}", i + 1, ext);
        std::fs::copy(r, work.join(&name)).map_err(|e| format!("참고 이미지 복사 실패: {}", e))?;
        files_desc.push_str(&format!("- {} : 참고 이미지 {}\n", name, i + 1));
    }

    let prompt = format!(
        r#"당신은 이커머스 상품 이미지 디자이너입니다. 현재 폴더의 파일들로 작업하세요.

작업 파일:
{files}
지시: {instruction}

규칙:
- 결과물은 반드시 현재 폴더에 result.png 로 저장하세요 (다른 파일명 금지).
- base 파일이 있으면 그것을 수정한 결과를, 없으면 지시대로 새로 만든 이미지를 result.png로 저장하세요.
- Python3의 PIL(Pillow)을 우선 사용하세요. 없으면 `pip3 install --user pillow`로 설치하세요.
- 참고 이미지(ref*)는 스타일·구도·소재 참고 또는 합성 소스로 사용할 수 있습니다.
- 텍스트를 그릴 때 한글은 /System/Library/Fonts/AppleSDGothicNeo.ttc 폰트를 사용하세요.
- 상세페이지용 이미지는 세로로 긴 구성(예: 860px 폭)이 일반적입니다. 지시에 크기가 있으면 따르세요.
- 완료 후 마지막 줄에 정확히 <EDIT_DONE> 만 출력하세요. 실패하면 <EDIT_FAIL: 이유> 를 출력하세요."#,
        files = if files_desc.is_empty() {
            "- (없음 — 새로 생성)\n".to_string()
        } else {
            files_desc
        },
        instruction = instruction
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    // 비전 참고: 첨부로도 전달해 모델이 이미지를 직접 보게 한다
    if let Some(base) = base_image {
        args.push("-i".into());
        args.push(base.display().to_string());
    }
    for r in ref_images.iter().take(6) {
        args.push("-i".into());
        args.push(r.display().to_string());
    }
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);

    let out = run_codex_streaming(&path, &args, &work, "AI 이미지 작업실")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<EDIT_FAIL:") {
        let reason: String = stdout[pos + "<EDIT_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        return Err(format!("AI 이미지 작업 실패:{}", reason.trim_end()));
    }
    let result = work.join("result.png");
    if !result.is_file() || std::fs::metadata(&result).map(|m| m.len()).unwrap_or(0) == 0 {
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "codex 실행 오류: {}",
                err.chars().take(400).collect::<String>()
            ));
        }
        return Err("AI가 result.png를 만들지 못했습니다 — 지시를 더 구체적으로 써 보세요".into());
    }
    Ok(result)
}

/// AI 조사 — 웹검색을 켠 codex로 상품/시장/가격 조사를 시키고 마크다운 보고서를 받는다.
pub fn research(question: &str, model: &str, effort: &str) -> Result<String, String> {
    let path = codex_path()?;
    let work = std::env::temp_dir().join(format!(
        "dta_ai_research_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let out_file = work.join("answer.md");

    let prompt = format!(
        r#"당신은 한국 이커머스(스마트스토어·쿠팡) 전문 MD·시장조사원입니다. 웹검색을 활용해 조사하세요.

질문: {question}

지침:
- 웹검색으로 현재 시세·경쟁 상품을 확인하고, 확인한 수치에는 출처(사이트명)를 붙이세요.
- 가격 조사라면: 최저가~최고가 분포, 주력 가격대, 배송비 포함 여부를 정리하세요.
- 마진 추천이라면: 예상 원가/사입가 가정 → 마켓 수수료(스마트스토어 약 6%, 쿠팡 약 10.8% 내외)와
  배송비·포장비를 반영한 적정 판매가와 마진율을 계산해 제시하세요. 가정은 명시하세요.
- 시장 조사라면: 수요 신호(검색량·리뷰수), 경쟁 강도, 차별화 포인트, 진입 리스크를 정리하세요.
- 검증 불가한 수치는 지어내지 말고 '추정'으로 표시하세요.
- 한국어 마크다운으로, 표를 적극 사용해 간결하게 작성하세요."#,
        question = question
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "read-only".into(),
        "--skip-git-repo-check".into(),
        "-c".into(),
        "tools.web_search=true".into(),
        "-o".into(),
        out_file.display().to_string(),
    ];
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);

    let out = run_codex_streaming(&path, &args, &work, "AI 리서치")?;
    let _ = out;

    let answer = std::fs::read_to_string(&out_file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&work);
    if answer.trim().is_empty() {
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "codex 실행 오류: {}",
                err.chars().take(400).collect::<String>()
            ));
        }
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if stdout.is_empty() {
            return Err("AI가 답을 반환하지 않았습니다".into());
        }
        return Ok(stdout);
    }
    Ok(answer.trim().to_string())
}

/// 상세페이지 AI 정리 — 첨부한 상세 이미지들을 비전으로 분류(상품/광고/쿠폰/안내)하고,
/// 유지·순서·썸네일 추천 + 상품명·텍스트 기반 옵션 그룹 제안을 JSON으로 받는다.
/// images: (첨부 파일명, 로컬 경로) — 상세페이지 구성 순서대로. 파일명은 프롬프트와 일치해야 한다.
pub fn organize_master(
    product_name: &str,
    images: &[(String, std::path::PathBuf)],
    detail_text: &str,
    options_desc: &str,
    coupang_attrs: &str,
    model: &str,
    effort: &str,
) -> Result<serde_json::Value, String> {
    let path = codex_path()?;
    let work = std::env::temp_dir().join(format!(
        "dta_ai_org_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;

    // 첨부 이름과 프롬프트 이름이 일치하도록 작업 폴더로 복사한다
    let mut files_desc = String::new();
    let mut attach: Vec<std::path::PathBuf> = Vec::new();
    for (name, p) in images.iter().take(AI_MAX_IMAGES) {
        let target = work.join(name);
        std::fs::copy(p, &target).map_err(|e| format!("이미지 복사 실패({}): {}", name, e))?;
        files_desc.push_str(&format!("- {}\n", name));
        attach.push(target);
    }

    let text_part = limit_detail_text(detail_text);
    let prompt = format!(
        r#"당신은 한국 이커머스(스마트스토어·쿠팡) 상품 페이지 MD입니다. 첨부된 이미지들은 한 상품의 상세페이지를 구성하는 이미지들입니다(첨부 순서 = 현재 상세 순서).

상품명: {name}
상세 텍스트(참고): {text}

첨부 이미지 (순서대로):
{files}
작업:
1. 각 이미지를 분류하세요 — role: "product"(상품 사진·상품 설명 이미지), "ad"(플랫폼·타판매자 광고/배너/이벤트), "coupon"(쿠폰·멤버십·할인 홍보), "notice"(배송·교환·주의 안내), "other".
   - ad·coupon 은 keep=false — 내 상세페이지에 남기면 안 되는 남의 홍보물입니다.
   - product·notice 는 keep=true. 판단이 애매하면 keep=true 로 두세요 (실수로 상품 이미지를 지우면 안 됩니다).
2. keep=true 이미지들의 자연스러운 순서를 order(1부터)로 정하세요 — 대표 상품컷 → 상세 설명 → 안내 순.
3. 썸네일로 가장 적합한 이미지 1장을 고르세요 — 상품이 크고 선명하게 나온 컷 (배너·쿠폰 금지). 마땅한 것이 없으면 null.
4. 상품명과 상세 텍스트에서 판매 옵션을 추론하세요 (예: 수량 1개/2개/3개, 맛, 사이즈). 명확한 근거가 없으면 빈 배열 [] 로 두세요. 최대 3그룹, 그룹당 최대 10개.
5. detail_text: 상세 텍스트에서 광고·멤버십·쿠폰 문구를 제거하고 상품 소개만 남긴 HTML(<h3>, <p>, <br>만 사용)로 정리하세요. 원문 텍스트가 없으면 "" 로 두세요. 새 내용을 지어내지 마세요.
6. name_ko: 새 판매용 상품명을 **반드시** 만드세요 (구매대행·위탁·리셀·사입 전 유형 공통, 빈 값 금지).
   - 원문(공급사 상품명)과 **동일하면 안 됩니다** — 같은 이름으로 재판매하면 검색 중복·차별화 실패로 이어지므로 문구를 재구성해 차별화하세요
   - 외국어(영어·중국어·일본어 등)라면 한국 이커머스 검색에 자연스러운 한국어로 번역 (브랜드명은 통용 표기 유지 가능)
   - 한국어라면 재작성: 핵심 키워드를 앞에, 브랜드·규격·수량은 정확히 보존, 검색에 도움이 되는 단어를 자연스럽게 2~3개 포함, 공급사식 키워드 나열·중복·특수문자 제거, 과장 문구 금지, 100자 이내
   - 상품이 무엇인지 왜곡하지 마세요 — 이름은 바꾸되 사실은 그대로
   새로 제안하는 옵션(option_groups)의 옵션명(title — 예: Color→색상)과 값(items — 예: Black→블랙)도 외국어라면 한국어로 번역해 반환하세요.
7. options_ko: 아래 '현재 옵션'이 외국어라면 같은 구조(그룹 순서·그룹당 값 개수·값 순서 그대로)로 한국어 번역한 배열을 반환하세요 — 형식 [{{"title":"색상","items":["블랙","화이트"]}}]. 직역이 아니라 한국 쇼핑몰에서 통용되는 자연스러운 표기로: Color→색상, Size→사이즈, Style→스타일, "1PCS"→"1개", "with box"→"박스 포함", 사이즈 코드(S/M/L/XL)·모델명·규격 숫자는 그대로 유지. 옵션명(title)은 쿠팡 카테고리 표준 속성명에 맞는 일반 명사(색상·사이즈·수량·용량·타입 등)로 쓰고 특수문자·영문 약어를 넣지 마세요. **쿠팡 허용 옵션 속성명: [{coupang_attrs}]** — 이 목록이 비어있지 않다면 옵션명(title)은 반드시 이 목록의 이름 중 의미가 맞는 것과 **정확히 일치**시키세요 (쿠팡은 카테고리 규격과 다른 옵션명을 반려합니다). 구조 변경·항목 추가/삭제/재정렬 금지. 현재 옵션이 없거나 이미 한국어면 [] 로 두세요.
8. name_coupang: 쿠팡 노출상품명 규격에 맞춘 상품명을 반드시 만드세요 — 구조는 "브랜드 + 제품명 + 핵심 속성(규격·수량)" 순서, 특수문자(!★♥[]{{}} 등)·이모지·프로모션 문구(할인, 무료배송, 최저가, 사은품 등)·검색 키워드 나열 금지, 동일 단어 반복 금지, 100자 이내. name_ko를 바탕으로 규격 위반 요소만 제거·정돈해도 됩니다.

현재 옵션:
{options}

결과를 현재 폴더의 verdict.json 파일에 아래 형식의 JSON만 저장하세요 (주석·설명 금지):
{{
  "images": [{{"file": "img1.jpg", "role": "product", "keep": true, "order": 1, "reason": "대표컷"}}],
  "thumbnail": "img1.jpg",
  "option_groups": [{{"title": "수량", "items": ["1개", "2개", "3개"]}}],
  "detail_text": "<p>...</p>",
  "name_ko": "새로 재구성한 판매용 상품명 (원문과 달라야 함)",
  "name_coupang": "쿠팡 노출 규격의 상품명 (브랜드+제품명+핵심 속성, 특수문자·프로모션 문구 없음)",
  "options_ko": []
}}
완료 후 마지막 줄에 정확히 <ORGANIZE_DONE> 만 출력하세요. 실패하면 <ORGANIZE_FAIL: 이유> 를 출력하세요."#,
        name = product_name,
        text = text_part,
        options = options_desc,
        coupang_attrs = coupang_attrs,
        files = if files_desc.is_empty() {
            "- (이미지 없음 — 텍스트·옵션만 정리)\n".to_string()
        } else {
            files_desc
        },
    );

    let mut args: Vec<String> = vec![
        "exec".into(),
        "--sandbox".into(),
        "workspace-write".into(),
        "--skip-git-repo-check".into(),
    ];
    for a in &attach {
        args.push("-i".into());
        args.push(a.display().to_string());
    }
    args.extend(model_args(model, effort));
    args.push("--".into());
    args.push(prompt);

    let out = run_codex_streaming(&path, &args, &work, "AI 정리")?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(pos) = stdout.rfind("<ORGANIZE_FAIL:") {
        let reason: String = stdout[pos + "<ORGANIZE_FAIL:".len()..]
            .chars()
            .take_while(|c| *c != '>')
            .collect();
        let _ = std::fs::remove_dir_all(&work);
        return Err(format!("AI 정리 실패:{}", reason.trim_end()));
    }
    // 1순위: verdict.json 파일, 2순위: stdout에서 JSON 블록 추출
    let raw = std::fs::read_to_string(work.join("verdict.json")).unwrap_or_default();
    let parsed: Option<serde_json::Value> = serde_json::from_str(raw.trim()).ok().or_else(|| {
        let s = stdout.find('{')?;
        let e = stdout.rfind('}')?;
        serde_json::from_str(&stdout[s..=e]).ok()
    });
    let _ = std::fs::remove_dir_all(&work);
    match parsed {
        Some(v) if v.is_object() => Ok(v),
        _ => {
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(format!(
                    "codex 실행 오류: {}",
                    err.chars().take(400).collect::<String>()
                ));
            }
            Err("AI가 verdict.json을 만들지 못했습니다 — 다시 시도해 보세요".into())
        }
    }
}

/// 네이버↔쿠팡 카테고리 연결 후보를 Codex가 검토한다.
/// 반환 형식: [{"naver_code","coupang_code","accept":true|false,"reason"}]
pub fn review_category_matches(
    candidates: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let path = codex_path()?;
    let prompt = format!(
        r#"당신은 한국 이커머스 카테고리 매핑 검수자입니다.
아래 후보는 네이버 스마트스토어 카테고리와 쿠팡 카테고리 연결입니다.
상품 종류와 상위 경로가 실제로 호환되는지 엄격히 판단하세요.
이름 일부가 같아도 용도·대상·재질·연령·부품/완제품이 다르면 거절하세요.
입력 순서를 유지하고 반드시 JSON 배열만 출력하세요.
각 원소: {{"naver_code":"...","coupang_code":"...","accept":true|false,"reason":"짧은 한국어 이유"}}

후보:
{}"#,
        candidates
    );
    let args = [
        "exec",
        "--sandbox",
        "read-only",
        "--skip-git-repo-check",
        "--",
        &prompt,
    ];
    let out = Command::new(&path)
        .args(args)
        .stdin(Stdio::null())
        .current_dir(std::env::temp_dir())
        .output()
        .map_err(|e| format!("codex 실행 실패: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let start = stdout
        .find('[')
        .ok_or_else(|| "Codex 검토 JSON을 찾지 못했습니다".to_string())?;
    let end = stdout
        .rfind(']')
        .ok_or_else(|| "Codex 검토 JSON이 완전하지 않습니다".to_string())?;
    serde_json::from_str(&stdout[start..=end])
        .map_err(|e| format!("Codex 검토 결과 해석 실패: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// UT-P1-024 (AI-003, AI-004): 첨부·글자 상한이 실제로 8개·2,000자다.
    #[test]
    fn ai_input_limits_are_eight_images_and_two_thousand_chars() {
        assert_eq!(AI_MAX_IMAGES, 8);
        assert_eq!(AI_MAX_DETAIL_CHARS, 2000);

        // 9개를 넘겨도 앞의 8개만 쓰인다
        let images: Vec<String> = (1..=9).map(|i| format!("img{i}.jpg")).collect();
        let used: Vec<&String> = images.iter().take(AI_MAX_IMAGES).collect();
        assert_eq!(used.len(), 8);
        assert_eq!(used.last().unwrap().as_str(), "img8.jpg");

        // 2,001자는 2,000자로 잘린다 (경계 포함)
        let long = "가".repeat(2001);
        assert_eq!(limit_detail_text(&long).chars().count(), 2000);
        let exact = "나".repeat(2000);
        assert_eq!(limit_detail_text(&exact).chars().count(), 2000);
        let short = "짧은 설명";
        assert_eq!(limit_detail_text(short), "짧은 설명");
        // 앞뒤 공백은 정리하고, 빈 텍스트는 표기로 대체한다
        assert_eq!(limit_detail_text("  설명  "), "설명");
        for empty in ["", "   ", "\n\t "] {
            assert_eq!(limit_detail_text(empty), "(없음)");
        }
        // 멀티바이트 경계에서 잘려도 문자열이 깨지지 않는다
        let emoji = "🧵".repeat(2100);
        assert_eq!(limit_detail_text(&emoji).chars().count(), 2000);
    }

    /// UT-P1-024 (AI-004): 응답에서 JSON을 못 찾으면 값을 만들어내지 않는다.
    #[test]
    fn broken_ai_responses_yield_no_object() {
        for text in [
            "",
            "설명만 있고 JSON이 없습니다",
            "{ 깨진 JSON",
            "{\"title\": }",
            "[1, 2, 3]",
        ] {
            assert!(last_json_object(text).is_none(), "{text:?}");
        }
    }

    /// UT-P1-024 (AI-004): 여러 JSON이 섞여 있으면 응답 스키마(title 포함)를 고른다.
    #[test]
    fn the_response_object_is_picked_from_noisy_output() {
        let text = r#"
            로그: {"step":"start"}
            중간 객체 {"note":"무시"}
            결과: {"title":"정리된 상품명","keep":[1,2],"detail":"<p>설명</p>"}
            꼬리말
        "#;
        let picked = last_json_object(text).expect("응답 객체");
        assert_eq!(picked["title"], "정리된 상품명");
        assert_eq!(picked["keep"][1], 2);

        // title 객체가 여러 개면 마지막 것(최종 응답)을 쓴다
        let repeated = r#"{"title":"초안"} ... {"title":"최종"}"#;
        assert_eq!(last_json_object(repeated).unwrap()["title"], "최종");

        // title이 없으면 첫 객체라도 돌려준다
        let no_title = r#"잡음 {"images":[1]} 잡음"#;
        assert_eq!(last_json_object(no_title).unwrap()["images"][0], 1);

        // 문자열 안의 중괄호에 속지 않는다
        let tricky = r#"{"title":"괄호 { 포함 }","ok":true}"#;
        let picked = last_json_object(tricky).expect("응답 객체");
        assert_eq!(picked["title"], "괄호 { 포함 }");
        assert_eq!(picked["ok"], true);
    }

    /// UT-P1-034 (AI-006): 모델·에포트 설정이 codex 인자로 그대로 전달된다.
    #[test]
    fn model_and_effort_settings_are_passed_through() {
        assert_eq!(
            model_args("gpt-5.6-luna", "low"),
            vec![
                "-m".to_string(),
                "gpt-5.6-luna".to_string(),
                "-c".to_string(),
                "model_reasoning_effort=\"low\"".to_string(),
            ]
        );
        // 공백은 정리하고, 비어 있으면 해당 인자를 넣지 않는다 (codex 기본값 사용)
        assert_eq!(
            model_args("  gpt-5.6-terra  ", "  "),
            vec!["-m".to_string(), "gpt-5.6-terra".to_string()]
        );
        assert_eq!(
            model_args("", "high"),
            vec!["-c".to_string(), "model_reasoning_effort=\"high\"".to_string()]
        );
        assert!(model_args("", "").is_empty());
    }
}
