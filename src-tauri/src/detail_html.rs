//! 상세페이지 HTML 정리 — 수집한 마켓 상세의 불필요한 태그·속성 제거, 이미지 표준화, 센터정렬.
//! 배포 시 자동 적용되고, 편집기의 [🧹 HTML 정리] 버튼으로 즉시 적용·저장할 수도 있다.

use regex::Regex;
use std::sync::OnceLock;

/// 마켓 상세에 들어가는 표준 이미지 스타일 (배포 조립 img_block과 동일)
pub const IMG_STYLE: &str = "max-width:100%;display:block;margin:0 auto";

/// 내용까지 통째로 지우는 블록 요소 (regex 크레이트는 역참조 미지원 → 태그별 패턴을 이어 붙임)
fn re_block() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let tags = [
            "script", "style", "noscript", "iframe", "svg", "form", "head", "title",
        ];
        let pat = tags
            .iter()
            .map(|t| format!(r"<{t}\b[^>]*>.*?</{t}\s*>"))
            .collect::<Vec<_>>()
            .join("|");
        Regex::new(&format!("(?is){}", pat)).unwrap()
    })
}

fn re_comment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap())
}

/// 홀로 있어도 지우는 태그 (여는/닫는 모두)
fn re_junk_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?is)</?(link|meta|base|embed|object|source|track|input|button|select|option|textarea|video|audio|canvas|map|area|script|style|iframe|form|a|font|html|body)\b[^>]*>")
            .unwrap()
    })
}

/// src 있는 img (src만 추출해 표준형으로 재작성)
fn re_img_src() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?is)<img\b[^>]*?src\s*=\s*["']([^"'<>]+)["'][^>]*>"#).unwrap())
}

fn re_img_any() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap())
}

/// 남은 태그의 속성 제거: <div class=..> → <div>, <br/> 유지
fn re_strip_attrs() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<([a-z][a-z0-9]*)\b[^>]*?(/?)>").unwrap())
}

/// 모든 태그 매칭 — 허용 목록 판정은 코드에서 (regex 크레이트는 look-ahead 미지원)
fn re_any_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<(/?)([a-z][a-z0-9]*)\s*(/?)>").unwrap())
}

const KEEP_TAGS: [&str; 26] = [
    "div", "p", "br", "h1", "h2", "h3", "h4", "h5", "h6", "strong", "b", "em", "i", "u", "s", "ul",
    "ol", "li", "table", "thead", "tbody", "tfoot", "tr", "td", "th", "center",
];

/// 빈 컨테이너 제거용 (역참조 대신 태그별 패턴)
fn re_empty_pair() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let tags = [
            "div",
            "p",
            "li",
            "ul",
            "ol",
            "table",
            "thead",
            "tbody",
            "tfoot",
            "tr",
            "td",
            "th",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "strong",
            "b",
            "em",
            "i",
            "u",
            "s",
            "center",
            "blockquote",
        ];
        // 공백 외에 &nbsp;·zero-width space 등 보이지 않는 문자만 든 컨테이너도 빈 것으로 취급
        let blank = r"(?:&nbsp;|[\s\x{200b}\x{200c}\x{feff}\x{00a0}\x{2060}])*";
        let pat = tags
            .iter()
            .map(|t| format!(r"<{t}>{blank}</{t}>"))
            .collect::<Vec<_>>()
            .join("|");
        Regex::new(&format!("(?is){}", pat)).unwrap()
    })
}

/// 상세페이지에 남겨도 되는 이미지 주소인지 (HTML-001, COM-005).
/// 마켓·미리보기에서 실행될 수 있는 스킴(javascript:, vbscript:, data: 등)은 모두 거부하고
/// http(s)와 프로토콜 상대·상대 경로만 허용한다.
fn safe_img_src(src: &str) -> bool {
    let value = src.trim();
    if value.is_empty() {
        return false;
    }
    // 제어문자·공백이 섞인 스킴 위장(java\tscript:)까지 걸러내기 위해 정규화 후 검사
    let normalized: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    for scheme in [
        "javascript:",
        "vbscript:",
        "data:",
        "file:",
        "about:",
        "blob:",
        "chrome-extension:",
    ] {
        if normalized.starts_with(scheme) {
            return false;
        }
    }
    // 스킴이 명시돼 있다면 http/https만 허용한다
    if let Some(colon) = normalized.find(':') {
        let scheme = &normalized[..colon];
        let is_scheme = !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.');
        // "//host/a.jpg?x=1:2" 처럼 경로 안의 콜론은 스킴이 아니다
        let before_path = normalized[..colon].find(['/', '?', '#']).is_none();
        if is_scheme && before_path && !matches!(scheme, "http" | "https") {
            return false;
        }
    }
    true
}

/// HTML에서 img 태그만 제거한 문자열 (텍스트·다른 태그는 유지) — AI 정리 시 텍스트 파트 추출용
pub fn without_imgs(html: &str) -> String {
    re_img_any().replace_all(html, "").into_owned()
}

/// detail_html에서 이미지 src 목록 추출 (등장 순서, 중복 제거)
pub fn extract_img_srcs(html: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cap in re_img_src().captures_iter(html) {
        let src = cap[1].trim().to_string();
        if (src.starts_with("http://") || src.starts_with("https://")) && !out.contains(&src) {
            out.push(src);
        }
    }
    out
}

const CENTER_WRAP: &str = "<div style=\"text-align:center\">";

/// 이미 clean()이 씌운 센터 래퍼가 전체를 감싸고 있으면 벗긴다 (재정리 시 중첩 방지).
/// 내부 div 여닫이 개수가 맞을 때만 — 아니면 끝의 </div>가 다른 요소 것이므로 그대로 둔다.
fn unwrap_center(s: &str) -> &str {
    let t = s.trim();
    if !t.starts_with(CENTER_WRAP) || !t.ends_with("</div>") {
        return t;
    }
    let inner = &t[CENTER_WRAP.len()..t.len() - "</div>".len()];
    let lower = inner.to_lowercase();
    let opens = lower.matches("<div").count();
    let closes = lower.matches("</div>").count();
    if opens == closes {
        inner.trim()
    } else {
        t
    }
}

/// 상세 HTML 정리: 불필요한 태그·속성 제거 + img 표준화(센터) + 전체 센터정렬 래핑.
/// 비어 있으면 빈 문자열을 돌려준다. 멱등 — 이미 정리된 HTML을 다시 넣어도 같다.
pub fn clean(html: &str) -> String {
    let trimmed = unwrap_center(html);
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = trimmed.to_string();
    s = re_block().replace_all(&s, "").into_owned();
    s = re_comment().replace_all(&s, "").into_owned();

    // img를 자리표시로 보호 (이후 태그 정리에 휩쓸리지 않게)
    let mut imgs: Vec<String> = Vec::new();
    s = re_img_src()
        .replace_all(&s, |cap: &regex::Captures| {
            let src = cap[1].trim();
            if !safe_img_src(src) {
                // 인라인 데이터·빈 src·실행 가능한 스킴(javascript: 등)은 버린다
                return String::new();
            }
            imgs.push(format!(r#"<img src="{}" style="{}" />"#, src, IMG_STYLE));
            format!("\u{1}IMG{}\u{1}", imgs.len() - 1)
        })
        .into_owned();
    s = re_img_any().replace_all(&s, "").into_owned(); // src 없는 img 제거

    s = re_junk_tag().replace_all(&s, "").into_owned();
    s = re_strip_attrs().replace_all(&s, "<$1$2>").into_owned();
    // 허용 목록 밖의 태그는 벗겨서 내용만 남긴다 (img는 자리표시로 보호된 뒤)
    s = re_any_tag()
        .replace_all(&s, |cap: &regex::Captures| {
            let name = cap[2].to_lowercase();
            if KEEP_TAGS.contains(&name.as_str()) {
                format!("<{}{}{}>", &cap[1], name, &cap[3])
            } else {
                String::new()
            }
        })
        .into_owned();

    // 빈 컨테이너는 몇 번 돌며 제거 (수집 상세는 div가 5겹 이상 중첩되기도 한다)
    for _ in 0..10 {
        let next = re_empty_pair().replace_all(&s, "").into_owned();
        if next == s {
            break;
        }
        s = next;
    }

    // img 복원
    for (i, tag) in imgs.iter().enumerate() {
        s = s.replace(&format!("\u{1}IMG{}\u{1}", i), tag);
    }

    // 닫히지 않은 마지막 태그 조각 제거 — 다음 정리 때 뒤따르는 </div>를 삼켜
    // 래퍼가 한 겹씩 늘어나는 것을 막는다 (수집 중 잘린 상세에서 발생)
    if let Some(open) = s.rfind('<') {
        if !s[open..].contains('>') {
            s.truncate(open);
        }
    }
    // 닫히지 않은 div를 보정해 결과가 항상 균형 잡힌 HTML이 되게 한다
    let opens = s.matches("<div").count();
    let closes = s.matches("</div>").count();
    if opens > closes {
        s.push_str(&"</div>".repeat(opens - closes));
    }

    // 공백 정돈
    let mut lines: Vec<&str> = s.lines().map(|l| l.trim_end()).collect();
    lines.retain(|l| !l.trim().is_empty());
    let s = lines.join("\n").trim().to_string();
    // 이미지가 하나도 없고, 태그·zero-width 문자를 걷어냈을 때 글자도 없으면 빈 상세로 처리
    let visible: String = re_any_tag()
        .replace_all(&s, "")
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200b}' | '\u{200c}' | '\u{feff}' | '\u{00a0}' | '\u{2060}'
            )
        })
        .collect();
    if s.is_empty() || (!s.contains("<img") && visible.trim().is_empty()) {
        return String::new();
    }
    // 센터정렬 래핑 (이미 감싸져 있으면 그대로)
    if s.starts_with(r#"<div style="text-align:center">"#) && s.ends_with("</div>") {
        s
    } else {
        format!("<div style=\"text-align:center\">\n{}\n</div>", s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_scripts_and_attrs() {
        let html = r#"<div class="wrap" onclick="hack()"><script>alert(1)</script>
            <p style="color:red">안내 문구</p>
            <img class="lazy" data-x="1" src="https://cdn.example.com/a.jpg" width="800">
            <a href="https://evil.example">링크</a><!-- 주석 --><span>텍스트</span></div>"#;
        let out = clean(html);
        assert!(out.starts_with("<div style=\"text-align:center\">"));
        assert!(out.contains(r#"<img src="https://cdn.example.com/a.jpg" style"#));
        assert!(out.contains("<p>안내 문구</p>"));
        assert!(out.contains("텍스트"));
        assert!(out.contains("링크")); // a는 벗기고 내용은 유지
        assert!(!out.contains("script"));
        assert!(!out.contains("onclick"));
        assert!(!out.contains("class="));
        assert!(!out.contains("href"));
        assert!(!out.contains("<!--"));
        assert!(!out.contains("<span>")); // 허용 목록 밖 → 벗김
    }

    #[test]
    fn clean_empty_and_junk_only() {
        assert_eq!(clean("   "), "");
        assert_eq!(clean("<script>x</script><div class=\"a\"> </div>"), "");
    }

    #[test]
    fn clean_zwsp_scaffold_becomes_empty() {
        // 수집 상세에서 흔한 빈 껍데기: 깊은 div 중첩 + zero-width space·&nbsp;만 든 p
        let html =
            "<div><div><div><div><p>\u{200b}</p></div></div><p>&nbsp; \u{00a0}</p></div></div>";
        assert_eq!(clean(html), "");
        // 이미지만 있는 상세는 비워지면 안 된다
        let imgs = r#"<div><img src="https://a.com/1.jpg"></div>"#;
        assert!(clean(imgs).contains("<img"));
    }

    #[test]
    fn extract_srcs_unique_http_only() {
        let html = r#"<img src="https://a.com/1.jpg"><img src='https://a.com/1.jpg'>
            <img src="/relative.jpg"><img src="https://b.com/2.png">"#;
        assert_eq!(
            extract_img_srcs(html),
            vec![
                "https://a.com/1.jpg".to_string(),
                "https://b.com/2.png".to_string()
            ]
        );
    }

    #[test]
    fn clean_keeps_img_without_quotes_dropped_and_no_double_wrap() {
        let once = clean("<p>본문</p>");
        let twice = clean(&once);
        assert_eq!(once, twice); // 멱등 — 다시 정리해도 그대로
    }

    /// UT-P1-019 (HTML-001): 실행 가능한 요소·속성·스킴이 하나도 남지 않는다.
    #[test]
    fn sanitizer_removes_every_executable_element_and_attribute() {
        let corpus = [
            r#"<svg onload="alert(1)"><circle r="10"/></svg>"#,
            r#"<img src="javascript:alert(1)">"#,
            r#"<img src=x onerror="alert(1)">"#,
            r#"<iframe src="https://evil.example/frame"></iframe>"#,
            r#"<form action="https://evil.example"><input name="card"><button>보내기</button></form>"#,
            r#"<a href="javascript:alert(1)">클릭</a>"#,
            r#"<div style="background:url(javascript:alert(1))">배경</div>"#,
            r#"<object data="https://evil.example/x.swf"></object>"#,
            r#"<embed src="https://evil.example/x.swf">"#,
            r#"<video src="https://evil.example/x.mp4" autoplay></video>"#,
            r#"<audio src="https://evil.example/x.mp3" onplay="alert(1)"></audio>"#,
            r#"<meta http-equiv="refresh" content="0;url=https://evil.example">"#,
            r#"<base href="https://evil.example/">"#,
            r#"<link rel="stylesheet" href="https://evil.example/x.css">"#,
            r#"<style>body{background:url(https://evil.example/x)}</style>"#,
            r#"<script src="https://evil.example/x.js"></script>"#,
            r#"<noscript><img src="https://evil.example/track.gif"></noscript>"#,
            r#"<body onload="alert(1)"><p>본문</p></body>"#,
            r#"<textarea onfocus="alert(1)">입력</textarea>"#,
            r#"<img src="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=">"#,
        ];
        for html in corpus {
            let out = clean(html).to_lowercase();
            for forbidden in [
                "<script", "<iframe", "<svg", "<form", "<object", "<embed", "<video", "<audio",
                "<style", "<link", "<meta", "<base", "<input", "<button", "<textarea",
                "onload", "onerror", "onclick", "onfocus", "onplay", "javascript:", "data:",
                "http-equiv", "href=", "action=", "style=\"background",
            ] {
                assert!(
                    !out.contains(forbidden),
                    "{html}\n→ {out}\n에 {forbidden}가 남았다"
                );
            }
        }
    }

    /// UT-P1-019 (HTML-001): 공격 문자열 틈에서도 정상 콘텐츠는 보존된다.
    #[test]
    fn sanitizer_preserves_legitimate_content_around_attacks() {
        let html = r#"<div class="wrap">
            <script>alert(1)</script>
            <h2 style="font-size:20px">제품 특징</h2>
            <ul><li>가볍고 튼튼합니다</li><li>A/S 1년</li></ul>
            <img src="https://cdn.example.com/detail-1.jpg" onerror="alert(1)">
            <table><tr><td>소재</td><td>면 100%</td></tr></table>
            <iframe src="https://evil.example"></iframe>
            <a href="javascript:alert(1)">자세히 보기</a>
        </div>"#;
        let out = clean(html);
        assert!(out.contains("<h2>제품 특징</h2>"));
        assert!(out.contains("<li>가볍고 튼튼합니다</li>"));
        assert!(out.contains("<li>A/S 1년</li>"));
        assert!(out.contains("<td>면 100%</td>"));
        assert!(out.contains(r#"<img src="https://cdn.example.com/detail-1.jpg""#));
        assert!(out.contains("자세히 보기"), "링크 텍스트는 남는다");
        let lower = out.to_lowercase();
        assert!(!lower.contains("<script"));
        assert!(!lower.contains("<iframe"));
        assert!(!lower.contains("onerror"));
        assert!(!lower.contains("javascript:"));
    }

    /// UT-P1-019 (HTML-001): 깨진 HTML·중첩 공격에도 패닉 없이 안전한 결과를 낸다.
    #[test]
    fn sanitizer_handles_malformed_and_nested_payloads() {
        let cases = [
            "<scr<script>ipt>alert(1)</script>",
            "<div><p>닫히지 않은 문단<div><img src=\"https://a.com/1.jpg\"",
            "<<>><div>>텍스트<//div>",
            "<IMG SRC=\"https://a.com/UP.JPG\" >",
            "<div><div><div><div><div>깊은 중첩</div></div></div></div></div>",
            &"<div>".repeat(200),
            &format!("<p>{}</p>", "가".repeat(20_000)),
        ];
        for html in cases {
            let out = clean(html);
            let lower = out.to_lowercase();
            assert!(!lower.contains("<script"), "{html}");
            assert!(!lower.contains("alert(1)"), "{html}");
            // 결과는 항상 빈 문자열이거나 센터 래퍼로 감싼 형태다
            assert!(
                out.is_empty() || out.starts_with(r#"<div style="text-align:center">"#),
                "{html} → {out}"
            );
            // 반복 정리가 고정점으로 수렴한다 — 깨진 입력이 래퍼를 무한히 쌓지 않는다
            let mut current = out.clone();
            for _ in 0..5 {
                let next = clean(&current);
                if next == current {
                    break;
                }
                assert!(
                    next.len() <= current.len() + out.len(),
                    "{html}: 반복 정리가 결과를 계속 키운다"
                );
                current = next;
            }
            assert_eq!(clean(&current), current, "{html}: 고정점에 수렴하지 않았다");
        }
    }

    /// UT-P1-019 (HTML-001, COM-005): 이미지 주소는 http(s)·상대 경로만 남고
    /// 실행 가능한 스킴은 이미지째 제거된다.
    #[test]
    fn only_safe_image_sources_survive() {
        for good in [
            "https://cdn.example.com/a.jpg",
            "http://cdn.example.com/a.jpg",
            "//cdn.example.com/a.jpg",
            "/images/a.jpg",
            "a.jpg",
            "https://cdn.example.com/a.jpg?w=800&h=600",
            "https://cdn.example.com/사진.jpg",
        ] {
            assert!(safe_img_src(good), "{good}는 허용되어야 한다");
            let out = clean(&format!(r#"<div><img src="{good}"></div>"#));
            assert!(out.contains("<img"), "{good} 이미지가 사라졌다: {out}");
        }

        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "java\tscript:alert(1)",
            " javascript:alert(1)",
            "vbscript:msgbox(1)",
            "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
            "data:text/html,<script>alert(1)</script>",
            "file:///etc/passwd",
            "about:blank",
            "blob:https://evil.example/uuid",
            "chrome-extension://abcd/x.png",
        ] {
            assert!(!safe_img_src(bad), "{bad:?}는 거부되어야 한다");
            let out = clean(&format!(r#"<div><p>본문</p><img src="{bad}"></div>"#));
            assert!(!out.contains("<img"), "{bad:?} 이미지가 남았다: {out}");
            assert!(out.contains("본문"), "정상 콘텐츠는 유지되어야 한다: {out}");
        }
    }
}
