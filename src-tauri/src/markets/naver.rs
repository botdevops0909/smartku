//! 네이버 커머스API (스마트스토어)
//! 인증: OAuth2 client_credentials + bcrypt 전자서명
//! 문서: https://apicenter.commerce.naver.com/docs

use super::{
    http, need, Creds, FetchedOrder, FetchedProduct, MarketCategory, NewListing, RegisteredProduct,
};
use base64::Engine;
use chrono::{Duration, FixedOffset, SecondsFormat, Utc};
use serde_json::Value;

const BASE: &str = "https://api.commerce.naver.com/external";

/// client_secret_sign 생성 (공식 스펙):
/// password = "{client_id}_{timestamp_ms}", salt = client_secret(bcrypt MCF salt 문자열, $2a$10$...)
/// bcrypt 해시 문자열(60자 MCF)의 UTF-8 바이트를 URL-safe base64로 인코딩 (공식 Java 예제와 동일)
fn make_sign(client_id: &str, client_secret: &str, timestamp_ms: i64) -> Result<String, String> {
    let password = format!("{}_{}", client_id, timestamp_ms);
    let hashed = pwhash::bcrypt::hash_with(client_secret, password.as_str()).map_err(|e| {
        format!(
            "bcrypt 서명 생성 실패: {} (Client Secret이 $2a$로 시작하는지 확인)",
            e
        )
    })?;
    Ok(base64::engine::general_purpose::URL_SAFE.encode(hashed.as_bytes()))
}

/// 토큰 캐시 (client_id → (token, 만료시각)) — 벌크 재고·가격 반영처럼 연속 호출 시
/// 매번 재발급하면 인증 rate limit에 걸리므로 만료 60초 전까지 재사용한다.
static TOKEN_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (String, std::time::Instant)>>,
> = std::sync::OnceLock::new();

async fn get_token(creds: &Creds) -> Result<String, String> {
    let client_id = need(creds, "client_id", "네이버 Client ID")?;
    let client_secret = need(creds, "client_secret", "네이버 Client Secret")?;
    let cache = TOKEN_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(map) = cache.lock() {
        if let Some((token, expiry)) = map.get(client_id) {
            if std::time::Instant::now() < *expiry {
                return Ok(token.clone());
            }
        }
    }
    let ts = Utc::now().timestamp_millis();
    let sign = make_sign(client_id, client_secret, ts)?;

    let resp = http()?
        .post(format!("{}/v1/oauth2/token", BASE))
        .form(&[
            ("client_id", client_id),
            ("timestamp", &ts.to_string()),
            ("client_secret_sign", &sign),
            ("grant_type", "client_credentials"),
            ("type", "SELF"),
        ])
        .send()
        .await
        .map_err(|e| format!("네이버 토큰 요청 실패: {}", e))?;

    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 인증 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    let token = body["access_token"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| "네이버 토큰 응답에 access_token이 없습니다".to_string())?;
    // expires_in(초) 기준으로 캐시 — 60초 여유, 응답에 없으면 30분 가정
    let expires_in = body["expires_in"].as_i64().unwrap_or(1800).max(120) as u64;
    if let Ok(mut map) = cache.lock() {
        map.insert(
            client_id.to_string(),
            (
                token.clone(),
                std::time::Instant::now() + std::time::Duration::from_secs(expires_in - 60),
            ),
        );
    }
    Ok(token)
}

pub async fn test_connection(creds: &Creds) -> Result<String, String> {
    get_token(creds).await?;
    Ok("네이버 커머스API 인증 성공".into())
}

/// 네이버 반품 택배사 목록 — GET /v2/product-delivery-info/return-delivery-companies.
/// 실측 응답: {returnDeliveryCompanies:[{id,name,returnDeliveryCompanyPriorityType}]}.
pub async fn return_delivery_companies(creds: &Creds) -> Result<Vec<Value>, String> {
    let body = get_probe(creds, "/v2/product-delivery-info/return-delivery-companies", "").await?;
    let list = body["returnDeliveryCompanies"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    Ok(list
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c["id"].as_i64().unwrap_or(0),
                "name": c["name"].as_str().unwrap_or(""),
                "priority": c["returnDeliveryCompanyPriorityType"].as_str().unwrap_or(""),
            })
        })
        .collect())
}

/// 임의 GET 프로브 — 정산 등 미확정 엔드포인트의 실제 스키마를 라이브로 발견하기 위한 도구.
/// path는 /external 이후 경로(예: /v1/pay-settle/settle/case), query는 '?' 없이.
/// 오류 시 상태코드+본문을 보존(text 먼저 읽음)해 필요한 파라미터를 알 수 있게 한다.
pub async fn get_probe(creds: &Creds, path: &str, query: &str) -> Result<Value, String> {
    let token = get_token(creds).await?;
    let url = if query.is_empty() {
        format!("{}{}", BASE, path)
    } else {
        format!("{}{}?{}", BASE, path, query)
    };
    let resp = http()?
        .get(url)
        .header("Authorization", format!("Bearer {}", token))
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("네이버 요청 실패: {}", e))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["message"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| text.chars().take(500).collect());
        return Err(format!("네이버 오류({}): {}", status, msg));
    }
    Ok(body)
}

/// 제한 태그 검사: GET /v2/tags/restricted-tags?tags=a,b — 사용할 수 없는 태그 목록을 반환한다.
pub async fn check_restricted_tags(creds: &Creds, tags: &[String]) -> Result<Vec<String>, String> {
    if tags.is_empty() {
        return Ok(vec![]);
    }
    let token = get_token(creds).await?;
    let joined = tags.join(",");
    let resp = http()?
        .get(format!("{}/v2/tags/restricted-tags", BASE))
        .query(&[("tags", joined.as_str())])
        .header("Authorization", format!("Bearer {}", token))
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("네이버 제한 태그 조회 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 제한 태그 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    // 응답 형태 방어적 파싱: ["태그", ...] 또는 [{"tag"|"text": "...", "restricted": bool}, ...]
    let empty = vec![];
    let arr = body.as_array().unwrap_or(&empty);
    Ok(arr
        .iter()
        .filter_map(|it| {
            if let Some(s) = it.as_str() {
                return Some(s.to_string());
            }
            let name = it["tag"].as_str().or_else(|| it["text"].as_str())?;
            match it.get("restricted") {
                Some(v) => {
                    if v.as_bool().unwrap_or(true) {
                        Some(name.to_string())
                    } else {
                        None
                    }
                }
                None => Some(name.to_string()),
            }
        })
        .collect())
}

/// 네이버 태그 입력 규칙 적용 — 태그 안 공백 제거(네이버는 띄어쓰기 불허), 빈 값 제외, 중복 제거, 최대 10개
pub fn sanitize_seller_tags(keywords: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in keywords {
        let cleaned: String = k.split_whitespace().collect();
        if !cleaned.is_empty() && !out.contains(&cleaned) {
            out.push(cleaned);
        }
        if out.len() >= 10 {
            break;
        }
    }
    out
}

/// 전체 카테고리 조회: GET /v1/categories (한 번에 전체 목록 반환, ~5800개)
pub async fn fetch_categories(creds: &Creds) -> Result<Vec<MarketCategory>, String> {
    let token = get_token(creds).await?;
    let resp = http()?
        .get(format!("{}/v1/categories", BASE))
        .header("Authorization", format!("Bearer {}", token))
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| format!("네이버 카테고리 조회 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 카테고리 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    let list = body
        .as_array()
        .ok_or_else(|| "네이버 카테고리 응답이 배열이 아닙니다".to_string())?;
    Ok(list
        .iter()
        .map(|c| MarketCategory {
            code: c["id"].as_str().unwrap_or_default().to_string(),
            name: c["name"].as_str().unwrap_or_default().to_string(),
            full_name: c["wholeCategoryName"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            leaf: c["last"].as_bool().unwrap_or(false),
        })
        .filter(|c| !c.code.is_empty())
        .collect())
}

/// 원산지 코드 조회: GET /v1/product-origin-areas (전체 목록 — 이름/코드 필터는 호출부에서)
pub async fn fetch_origin_areas(creds: &Creds) -> Result<Vec<(String, String)>, String> {
    let token = get_token(creds).await?;
    let resp = http()?
        .get(format!("{}/v1/product-origin-areas", BASE))
        .header("Authorization", format!("Bearer {}", token))
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|e| format!("네이버 원산지 조회 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 원산지 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    // 루트 배열 또는 contents/originAreas/기타 키 아래 배열 형태 모두 수용
    let empty = Vec::new();
    let list = body
        .as_array()
        .or_else(|| body["contents"].as_array())
        .or_else(|| body["originAreas"].as_array())
        .or_else(|| {
            // 객체 응답이면 첫 번째 배열 값을 채택 — 문서 개정으로 최상위 키가 바뀌어도 동작
            body.as_object()
                .and_then(|o| o.values().find(|v| v.is_array()))
                .and_then(|v| v.as_array())
        })
        .unwrap_or(&empty);
    if list.is_empty() {
        let head: String = body.to_string().chars().take(600).collect();
        eprintln!(
            "[naver] 원산지 응답에서 배열을 찾지 못함 — 응답 머리: {}",
            head
        );
    }
    Ok(list
        .iter()
        .map(|a| {
            let code = a["code"]
                .as_str()
                .or_else(|| a["originAreaCode"].as_str())
                .or_else(|| a["id"].as_str())
                .unwrap_or_default()
                .to_string();
            let name = a["name"]
                .as_str()
                .or_else(|| a["originAreaName"].as_str())
                .or_else(|| a["text"].as_str())
                .or_else(|| a["label"].as_str())
                .unwrap_or_default()
                .to_string();
            (code, name)
        })
        .filter(|(c, _)| !c.is_empty())
        .collect())
}

pub async fn fetch_orders(creds: &Creds) -> Result<Vec<FetchedOrder>, String> {
    let token = get_token(creds).await?;
    let client = http()?;

    // 1) 최근 24시간 내 상태 변경된 상품주문 ID 수집 (300건 초과 시 more 페이징)
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let mut from = (Utc::now() - Duration::hours(24))
        .with_timezone(&kst)
        .to_rfc3339_opts(SecondsFormat::Millis, false);
    let mut more_sequence: Option<String> = None;
    let mut ids: Vec<String> = Vec::new();

    for _ in 0..20 {
        let mut req = client
            .get(format!(
                "{}/v1/pay-order/seller/product-orders/last-changed-statuses",
                BASE
            ))
            .bearer_auth(&token)
            .query(&[("lastChangedFrom", from.as_str())]);
        if let Some(seq) = &more_sequence {
            req = req.query(&[("moreSequence", seq.as_str())]);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("네이버 주문 목록 요청 실패: {}", e))?;

        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(format!(
                "네이버 주문 조회 실패({}): {}",
                status,
                body["message"].as_str().unwrap_or(&body.to_string())
            ));
        }

        let data = &body["data"];
        if let Some(arr) = data["lastChangeStatuses"].as_array() {
            ids.extend(
                arr.iter()
                    .filter_map(|v| v["productOrderId"].as_str().map(String::from)),
            );
        }

        let more = &data["more"];
        if more.is_object() {
            if let Some(mf) = more["moreFrom"].as_str() {
                from = mf.to_string();
            }
            more_sequence = more["moreSequence"]
                .as_str()
                .map(String::from)
                .or_else(|| more["moreSequence"].as_i64().map(|v| v.to_string()));
        } else {
            break;
        }
    }

    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(vec![]);
    }

    // 2) 상품주문 상세 조회 (최대 300건 단위)
    let mut out = Vec::new();
    for chunk in ids.chunks(300) {
        let resp = client
            .post(format!("{}/v1/pay-order/seller/product-orders/query", BASE))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "productOrderIds": chunk }))
            .send()
            .await
            .map_err(|e| format!("네이버 주문 상세 요청 실패: {}", e))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(format!(
                "네이버 주문 상세 조회 실패({}): {}",
                status,
                body["message"].as_str().unwrap_or(&body.to_string())
            ));
        }
        if let Some(arr) = body["data"].as_array() {
            for item in arr {
                let po = &item["productOrder"];
                let ord = &item["order"];
                let date = ord["orderDate"]
                    .as_str()
                    .or_else(|| ord["paymentDate"].as_str())
                    .unwrap_or("")
                    .chars()
                    .take(10)
                    .collect::<String>();
                let sa = &po["shippingAddress"];
                let address = format!(
                    "{} {}",
                    sa["baseAddress"].as_str().unwrap_or(""),
                    sa["detailedAddress"].as_str().unwrap_or("")
                )
                .trim()
                .to_string();
                out.push(FetchedOrder {
                    order_no: po["productOrderId"].as_str().unwrap_or("").to_string(),
                    product: po["productName"]
                        .as_str()
                        .unwrap_or("(상품명 없음)")
                        .to_string(),
                    qty: po["quantity"].as_i64().unwrap_or(1),
                    amount: po["totalPaymentAmount"].as_i64().unwrap_or(0),
                    buyer: ord["ordererName"].as_str().unwrap_or("").to_string(),
                    status: map_status(po["productOrderStatus"].as_str().unwrap_or("")),
                    date,
                    receiver: sa["name"].as_str().unwrap_or("").to_string(),
                    phone: sa["tel1"].as_str().unwrap_or("").to_string(),
                    address,
                    memo: po["shippingMemo"].as_str().unwrap_or("").to_string(),
                });
            }
        }
    }
    Ok(out)
}

/// 주문 상태 변경 공통 응답 검사: data.failProductOrderInfos 가 있으면 실패 메시지로 변환
fn check_order_action_response(body: &Value, action_label: &str) -> Result<(), String> {
    if let Some(arr) = body["data"]["failProductOrderInfos"].as_array() {
        if !arr.is_empty() {
            let msg = arr
                .iter()
                .map(|f| {
                    format!(
                        "{}: {}",
                        f["productOrderId"].as_str().unwrap_or("?"),
                        f["message"]
                            .as_str()
                            .or_else(|| f["code"].as_str())
                            .unwrap_or("실패")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!("네이버 {} 실패 — {}", action_label, msg));
        }
    }
    Ok(())
}

async fn order_action_post(
    creds: &Creds,
    url: String,
    payload: Value,
    action_label: &str,
) -> Result<(), String> {
    let token = get_token(creds).await?;
    let resp = http()?
        .post(url)
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("네이버 {} 요청 실패: {}", action_label, e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 {} 실패({}): {}",
            action_label,
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    check_order_action_response(&body, action_label)
}

/// 발주확인: 신규주문 → 배송준비
pub async fn confirm_order(creds: &Creds, product_order_id: &str) -> Result<(), String> {
    order_action_post(
        creds,
        format!("{}/v1/pay-order/seller/product-orders/confirm", BASE),
        serde_json::json!({ "productOrderIds": [product_order_id] }),
        "발주확인",
    )
    .await
}

/// 발송처리: 배송준비 → 배송중 (택배사 코드 + 송장번호 필수)
pub async fn dispatch_order(
    creds: &Creds,
    product_order_id: &str,
    delivery_company: &str,
    tracking_no: &str,
) -> Result<(), String> {
    if delivery_company.trim().is_empty() || tracking_no.trim().is_empty() {
        return Err("발송처리에는 택배사와 송장번호가 필요합니다".into());
    }
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let dispatch_date = Utc::now()
        .with_timezone(&kst)
        .to_rfc3339_opts(SecondsFormat::Millis, false);
    order_action_post(
        creds,
        format!("{}/v1/pay-order/seller/product-orders/dispatch", BASE),
        serde_json::json!({
            "dispatchProductOrders": [{
                "productOrderId": product_order_id,
                "deliveryMethod": "DELIVERY",
                "deliveryCompanyCode": delivery_company,
                "trackingNumber": tracking_no,
                "dispatchDate": dispatch_date
            }]
        }),
        "발송처리",
    )
    .await
}

/// 취소요청 승인: 취소요청 → 취소완료
pub async fn approve_cancel(creds: &Creds, product_order_id: &str) -> Result<(), String> {
    // 공식 경로: .../product-orders/{id}/claim/cancel/approve — /claim/ 누락 시 404
    order_action_post(
        creds,
        format!(
            "{}/v1/pay-order/seller/product-orders/{}/claim/cancel/approve",
            BASE, product_order_id
        ),
        serde_json::json!({}),
        "취소승인",
    )
    .await
}

/// 반품요청 승인: 반품요청(수거완료) → 반품완료·환불
pub async fn approve_return(creds: &Creds, product_order_id: &str) -> Result<(), String> {
    order_action_post(
        creds,
        format!(
            "{}/v1/pay-order/seller/product-orders/{}/claim/return/approve",
            BASE, product_order_id
        ),
        serde_json::json!({}),
        "반품승인",
    )
    .await
}

/// 교환 재배송 처리: 교환요청(수거완료) → 교환 상품 재배송 (택배사·송장 필수)
pub async fn dispatch_exchange(
    creds: &Creds,
    product_order_id: &str,
    delivery_company: &str,
    tracking_no: &str,
) -> Result<(), String> {
    if delivery_company.trim().is_empty() || tracking_no.trim().is_empty() {
        return Err("교환 재배송에는 택배사와 송장번호가 필요합니다".into());
    }
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let dispatch_date = Utc::now()
        .with_timezone(&kst)
        .to_rfc3339_opts(SecondsFormat::Millis, false);
    order_action_post(
        creds,
        format!(
            "{}/v1/pay-order/seller/product-orders/{}/claim/exchange/dispatch",
            BASE, product_order_id
        ),
        serde_json::json!({
            "reDeliveryMethod": "DELIVERY",
            "reDeliveryCompanyCode": delivery_company,
            "reDeliveryTrackingNumber": tracking_no,
            "reDeliveryDate": dispatch_date
        }),
        "교환 재배송",
    )
    .await
}

/// 판매자 상품 목록 조회: POST /v1/products/search (page/size 페이징)
pub async fn fetch_products(creds: &Creds) -> Result<Vec<FetchedProduct>, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let mut out = Vec::new();
    let mut page = 1i64;

    // totalPages까지 전부 순회 — 페이지 고정 상한을 두면 상품이 많은 계정에서 조용히 잘린다.
    // 폭주 방지 안전핀만 넉넉히 (500페이지 = 5만 상품)
    let mut retry = 0u32;
    for _ in 0..500 {
        let resp = client
            .post(format!("{}/v1/products/search", BASE))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "page": page, "size": 100 }))
            .send()
            .await
            .map_err(|e| format!("네이버 상품 목록 요청 실패: {}", e))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.as_u16() == 429 && retry < 3 {
            // 속도 제한 — 점점 길게 쉬고 같은 페이지 재시도
            retry += 1;
            tokio::time::sleep(std::time::Duration::from_secs(8 * retry as u64)).await;
            continue;
        }
        if !status.is_success() {
            return Err(format!(
                "네이버 상품 조회 실패({}): {}",
                status,
                body["message"].as_str().unwrap_or(&body.to_string())
            ));
        }
        retry = 0;

        // 봉투({data:...}) 유무 모두 대응
        let root = if body["data"].is_object() {
            &body["data"]
        } else {
            &body
        };
        let contents = root["contents"].as_array().cloned().unwrap_or_default();
        if contents.is_empty() {
            break;
        }

        for c in &contents {
            let origin_no = c["originProductNo"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_default();
            if let Some(cps) = c["channelProducts"].as_array() {
                for cp in cps {
                    out.push(parse_channel_product(cp, &origin_no));
                }
            } else {
                out.push(parse_channel_product(c, &origin_no));
            }
        }

        let total_pages = root["totalPages"].as_i64().unwrap_or(1);
        if page >= total_pages {
            break;
        }
        page += 1;
    }
    Ok(out)
}

fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_f64().map(|v| v.round() as i64))
        .or_else(|| {
            value
                .as_str()
                .and_then(|v| v.replace(',', "").trim().parse().ok())
        })
}

fn parse_channel_product(cp: &Value, fallback_no: &str) -> FetchedProduct {
    let stock = json_i64(&cp["stockQuantity"]).unwrap_or(0);
    let sku = cp["sellerManagementCode"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .or_else(|| cp["channelProductNo"].as_i64().map(|v| v.to_string()))
        .unwrap_or_else(|| fallback_no.to_string());
    let status = match cp["statusType"].as_str().unwrap_or("") {
        "SALE" => {
            if stock == 0 {
                "품절".to_string()
            } else if stock <= 20 {
                "품절임박".to_string()
            } else {
                "판매중".to_string()
            }
        }
        "OUTOFSTOCK" => "품절".to_string(),
        "SUSPENSION" => "판매중지".to_string(),
        "WAIT" => "판매대기".to_string(),
        "" => "판매중".to_string(),
        other => other.to_string(),
    };
    FetchedProduct {
        name: cp["name"].as_str().unwrap_or("(상품명 없음)").to_string(),
        sku,
        price: json_i64(&cp["salePrice"])
            .or_else(|| json_i64(&cp["originalPrice"]))
            .unwrap_or(0),
        stock,
        status,
        image_url: cp["representativeImage"]["url"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        origin_no: fallback_no.to_string(),
        detail_html: String::new(),
        images: Vec::new(),
        options_json: String::new(),
        registration_json: String::new(),
    }
}

/// 상품 상세 보강 — 원상품 조회로 상세페이지 HTML·이미지 목록·옵션(조합)을 가져온다.
/// GET /v2/products/origin-products/{originProductNo}
pub async fn fetch_product_detail(
    creds: &Creds,
    origin_no: &str,
) -> Result<super::ProductDetail, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    // 대량 수집 중 429(속도 제한)가 나오면 점점 길게 쉬며 재시도
    let mut status;
    let mut body: Value;
    let mut attempt = 0u32;
    loop {
        let resp = client
            .get(format!(
                "{}/v2/products/origin-products/{}",
                BASE, origin_no
            ))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        status = resp.status();
        body = resp.json().await.unwrap_or(Value::Null);
        if status.as_u16() == 429 && attempt < 3 {
            attempt += 1;
            tokio::time::sleep(std::time::Duration::from_secs(8 * attempt as u64)).await;
            continue;
        }
        break;
    }
    if !status.is_success() {
        return Err(format!(
            "네이버 상품 상세 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    let op = &body["originProduct"];
    if !op.is_object() {
        return Err(format!(
            "네이버 상품 상세 응답 형식이 예상과 다릅니다: {}",
            body
        ));
    }

    let mut detail = super::ProductDetail {
        detail_html: op["detailContent"].as_str().unwrap_or("").to_string(),
        image_url: op["images"]["representativeImage"]["url"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        ..Default::default()
    };
    detail.price = json_i64(&op["salePrice"]).or_else(|| json_i64(&op["originalPrice"]));
    detail.stock = json_i64(&op["stockQuantity"]);
    if let Some(arr) = op["images"]["optionalImages"].as_array() {
        for img in arr {
            if let Some(u) = img["url"].as_str() {
                if !u.is_empty() {
                    detail.images.push(u.to_string());
                }
            }
        }
    }

    // 등록정보 — 카테고리·배송비·브랜드·제조사·검색태그 (registration 키는 앱 편집화면과 동일)
    let reg = &mut detail.registration;
    if let Some(cat) = op["leafCategoryId"].as_str() {
        if !cat.is_empty() {
            reg.insert("naver_category_id".into(), serde_json::json!(cat));
        }
    } else if let Some(cat) = op["leafCategoryId"].as_i64() {
        reg.insert(
            "naver_category_id".into(),
            serde_json::json!(cat.to_string()),
        );
    }
    let fee = &op["deliveryInfo"]["deliveryFee"];
    if fee.is_object() {
        if let Some(v) = fee["baseFee"].as_i64() {
            reg.insert("delivery_charge".into(), serde_json::json!(v.to_string()));
        }
        if let Some(v) = fee["freeConditionalAmount"].as_i64() {
            if v > 0 {
                reg.insert(
                    "free_ship_over_amount".into(),
                    serde_json::json!(v.to_string()),
                );
            }
        }
    }
    let claim = &op["deliveryInfo"]["claimDeliveryInfo"];
    if claim.is_object() {
        if let Some(v) = claim["returnDeliveryFee"].as_i64() {
            reg.insert("return_charge".into(), serde_json::json!(v.to_string()));
        }
        if let Some(v) = claim["exchangeDeliveryFee"].as_i64() {
            reg.insert("exchange_charge".into(), serde_json::json!(v.to_string()));
        }
    }
    let search = &op["detailAttribute"]["naverShoppingSearchInfo"];
    if let Some(b) = search["brandName"].as_str() {
        if !b.is_empty() {
            reg.insert("brand".into(), serde_json::json!(b));
        }
    }
    if let Some(m) = search["manufacturerName"].as_str() {
        if !m.is_empty() {
            reg.insert("manufacturer".into(), serde_json::json!(m));
        }
    }
    if let Some(tags) = op["detailAttribute"]["seoInfo"]["sellerTags"].as_array() {
        let kw: Vec<&str> = tags.iter().filter_map(|t| t["text"].as_str()).collect();
        if !kw.is_empty() {
            reg.insert("naver_keywords".into(), serde_json::json!(kw.join(",")));
        }
    }

    // 조합형 옵션 → 원본상품 optionsJson
    let oi = &op["detailAttribute"]["optionInfo"];
    if let Some(combs) = oi["optionCombinations"].as_array() {
        let gn = &oi["optionCombinationGroupNames"];
        let group_titles: Vec<String> = (1..=4)
            .filter_map(|i| gn[format!("optionGroupName{}", i)].as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let combos: Vec<(Vec<String>, String, i64, i64)> = combs
            .iter()
            .map(|c| {
                let values: Vec<String> = (1..=4)
                    .filter_map(|i| c[format!("optionName{}", i)].as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
                (
                    values,
                    c["sellerManagerCode"].as_str().unwrap_or("").to_string(),
                    c["price"].as_i64().unwrap_or(0),
                    c["stockQuantity"].as_i64().unwrap_or(0),
                )
            })
            .filter(|c| !c.0.is_empty())
            .collect();
        detail.options_json = super::options_json_from_combos(&group_titles, &combos);
    }
    Ok(detail)
}

/// 로컬 바이트를 네이버 이미지 저장소에 업로드해 공개 URL(shop-phinf.pstatic.net)을 받는다.
/// 이미지 보관함에서 로컬 파일을 마켓용 공개 URL로 발급할 때 사용.
pub async fn upload_image_bytes(
    creds: &Creds,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<String, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    upload_part(&client, &token, bytes, content_type).await
}

/// 대표이미지 업로드 — 네이버는 외부 URL을 직접 쓸 수 없어 업로드 API를 거쳐야 한다.
/// POST /v1/product-images/upload (multipart) → shop-phinf.pstatic.net URL 반환
async fn upload_image(
    client: &reqwest::Client,
    token: &str,
    image_url: &str,
) -> Result<String, String> {
    let img = client
        .get(image_url)
        .send()
        .await
        .map_err(|e| format!("썸네일 다운로드 실패: {}", e))?;
    if !img.status().is_success() {
        return Err(format!(
            "썸네일 다운로드 실패({}): {}",
            img.status(),
            image_url
        ));
    }
    let content_type = img
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_string();
    let bytes = img.bytes().await.map_err(|e| e.to_string())?;
    upload_part(client, token, bytes.to_vec(), &content_type).await
}

async fn upload_part(
    client: &reqwest::Client,
    token: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<String, String> {
    let ext = if content_type.contains("png") {
        "png"
    } else if content_type.contains("gif") {
        "gif"
    } else {
        "jpg"
    };

    let part = reqwest::multipart::Part::bytes(bytes)
        .file_name(format!("image.{}", ext))
        .mime_str(content_type)
        .map_err(|e| e.to_string())?;
    let form = reqwest::multipart::Form::new().part("imageFiles", part);

    let resp = client
        .post(format!("{}/v1/product-images/upload", BASE))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("네이버 이미지 업로드 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 이미지 업로드 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    body["images"][0]["url"]
        .as_str()
        .or_else(|| body["data"]["images"][0]["url"].as_str())
        .map(String::from)
        .ok_or_else(|| format!("이미지 업로드 응답에 URL이 없습니다: {}", body))
}

/// 등록 payload 조립 — 업로드된 이미지 URL·필터링된 태그를 받아 순수하게 구성.
/// register_product와 업로드 전문 미리보기(preview_register_payload)가 함께 사용한다.
fn build_register_payload(
    creds: &Creds,
    listing: &NewListing,
    category_id: &str,
    as_tel: &str,
    uploaded: &str,
    optional_images: &[Value],
    seller_tags: &[String],
) -> Value {
    let origin = creds
        .get("origin_area_code")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("0200037");
    let name: String = super::clean_name(&listing.name).chars().take(100).collect();
    let detail = if listing.detail_html.trim().is_empty() {
        format!(
            "<p>{}</p><p>상세 내용은 상품 정보를 참조해 주세요.</p>",
            name
        )
    } else {
        listing.detail_html.clone()
    };

    // 원산지가 수입(02로 시작)이면 수입사 항목이 필수
    let origin_info = if origin.starts_with("02") {
        serde_json::json!({ "originAreaCode": origin, "importer": "협력사" })
    } else {
        serde_json::json!({ "originAreaCode": origin })
    };
    let mut detail_attribute = serde_json::json!({
        "afterServiceInfo": {
            "afterServiceTelephoneNumber": as_tel,
            "afterServiceGuideContent": "판매자에게 문의해 주세요."
        },
        "originAreaInfo": origin_info,
        "minorPurchasable": true,
        // 상품정보제공고시 — 기타 재화(ETC)로 등록, 상세는 상세페이지 참조 처리
        "productInfoProvidedNotice": {
            "productInfoProvidedNoticeType": "ETC",
            "etc": {
                "returnCostReason": "상품상세 참조",
                "noRefundReason": "상품상세 참조",
                "qualityAssuranceStandard": "상품상세 참조",
                "compensationProcedure": "상품상세 참조",
                "troubleShootingContents": "상품상세 참조",
                "itemName": "상품상세 참조",
                "modelName": "상품상세 참조",
                "manufacturer": if listing.manufacturer.trim().is_empty() { "상품상세 참조" } else { listing.manufacturer.trim() },
                "customerServicePhoneNumber": as_tel
            }
        }
    });
    if !listing.brand.is_empty() || !listing.manufacturer.is_empty() {
        let mut search_info = serde_json::json!({});
        if !listing.brand.is_empty() {
            search_info["brandName"] = serde_json::json!(listing.brand);
        }
        if !listing.manufacturer.is_empty() {
            search_info["manufacturerName"] = serde_json::json!(listing.manufacturer);
        }
        detail_attribute["naverShoppingSearchInfo"] = search_info;
    }
    if !seller_tags.is_empty() {
        detail_attribute["seoInfo"] = serde_json::json!({
            "pageTitle": name.clone(),
            "sellerTags": seller_tags.iter().map(|keyword| {
                serde_json::json!({ "text": keyword })
            }).collect::<Vec<_>>()
        });
    }
    // 옵션(조합형 1~3그룹) — 옵션이 있으면 상품 재고는 옵션 합산으로 자동 계산됨
    let combos = listing.option_combinations();
    if !combos.is_empty() {
        let titles = listing.option_group_titles();
        let mut group_names = serde_json::Map::new();
        for (i, t) in titles.iter().enumerate() {
            group_names.insert(format!("optionGroupName{}", i + 1), serde_json::json!(t));
        }
        detail_attribute["optionInfo"] = serde_json::json!({
            "optionCombinationSortType": "CREATE",
            "optionCombinationGroupNames": group_names,
            "useStockManagement": true,
            "optionCombinations": combos.iter().map(|c| {
                let mut o = serde_json::Map::new();
                for (i, v) in c.values.iter().enumerate() {
                    o.insert(format!("optionName{}", i + 1), serde_json::json!(v));
                }
                o.insert("price".into(), serde_json::json!(c.extra_price));
                o.insert("stockQuantity".into(), serde_json::json!(c.stock.max(0)));
                if !c.sku.trim().is_empty() {
                    o.insert("sellerManagerCode".into(), serde_json::json!(c.sku.trim()));
                }
                o.insert("usable".into(), serde_json::json!(true));
                serde_json::Value::Object(o)
            }).collect::<Vec<_>>()
        });
    }

    let mut origin_product = serde_json::json!({
        "statusType": "SALE",
        "leafCategoryId": category_id,
        "name": name,
        "detailContent": detail,
        "images": {
            "representativeImage": { "url": uploaded },
            "optionalImages": optional_images
        },
        "salePrice": listing.price,
        "stockQuantity": listing.stock.max(0),
        "sellerManagementCode": listing.sku,
        "detailAttribute": detail_attribute
    });

    let outbound = creds
        .get("outbound_location_id")
        .map(|s| s.trim())
        .unwrap_or("");
    let returns = creds
        .get("return_address_id")
        .map(|s| s.trim())
        .unwrap_or("");
    if !outbound.is_empty() && !returns.is_empty() {
        let number = |key: &str, default: i64| {
            creds
                .get(key)
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(default)
        };
        let delivery_charge = number("delivery_charge", 0).max(0);
        let free_over = number("free_ship_over_amount", 0).max(0);
        let fee_type = if delivery_charge == 0 {
            "FREE"
        } else if free_over > 0 {
            "CONDITIONAL_FREE"
        } else {
            "PAID"
        };
        origin_product["deliveryInfo"] = serde_json::json!({
            "deliveryType": "DELIVERY",
            "deliveryAttributeType": "NORMAL",
            "deliveryCompany": creds.get("delivery_company").map(String::as_str).unwrap_or("CJGLS"),
            "outboundLocationId": outbound,
            "deliveryBundleGroupUsable": false,
            "deliveryFee": {
                "deliveryFeeType": fee_type,
                "baseFee": delivery_charge,
                "freeConditionalAmount": free_over,
                "deliveryFeePayType": "PREPAID"
            },
            "claimDeliveryInfo": {
                "returnDeliveryCompanyPriorityType": "PRIMARY",
                "returnDeliveryFee": number("return_charge", 2500).max(0),
                "exchangeDeliveryFee": number("exchange_charge", 5000).max(0),
                "shippingAddressId": outbound.parse::<i64>().unwrap_or(0),
                "returnAddressId": returns.parse::<i64>().unwrap_or(0)
            }
        });
    }

    // 마켓별 할인가 — 판매가와의 차액을 즉시할인(원 단위)으로 등록
    if listing.sale_price > 0 && listing.sale_price < listing.price {
        origin_product["customerBenefit"] = serde_json::json!({
            "immediateDiscountPolicy": {
                "discountMethod": {
                    "value": listing.price - listing.sale_price,
                    "unitType": "WON"
                }
            }
        });
    }

    serde_json::json!({
        "originProduct": origin_product,
        "smartstoreChannelProduct": {
            "naverShoppingRegistration": false,
            "channelProductDisplayStatusType": "ON"
        }
    })
}

/// 업로드 전문 미리보기 — 네트워크 없이 payload 구성. 이미지 업로드·제한태그 필터는 자리표시자/생략.
pub fn preview_register_payload(creds: &Creds, listing: &NewListing) -> Value {
    let category_id = creds
        .get("category_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(카테고리 미설정 — 등록정보에서 선택)".into());
    let as_tel = creds
        .get("as_tel")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(A/S 전화 미설정 — 마켓연동에서 저장)".into());
    let uploaded = if listing.image_url.trim().is_empty() {
        "(대표이미지 없음 — 썸네일을 추가하세요)".to_string()
    } else if listing.image_url.trim().starts_with('(') {
        listing.image_url.trim().to_string()
    } else {
        format!(
            "(배포 시 네이버 저장소 업로드) {}",
            listing.image_url.trim()
        )
    };
    let optional: Vec<Value> = listing
        .additional_images
        .iter()
        .take(9)
        .map(|u| serde_json::json!({ "url": format!("(배포 시 업로드) {}", u) }))
        .collect();
    let tags = sanitize_seller_tags(&listing.keywords);
    build_register_payload(
        creds,
        listing,
        &category_id,
        &as_tel,
        &uploaded,
        &optional,
        &tags,
    )
}

/// 수집된 CS 문의 1건 (마켓 공통 중간 형태)
#[derive(Debug, Clone)]
pub struct FetchedInquiry {
    pub inquiry_id: String,
    /// "상품문의" | "고객문의" 등
    pub kind: String,
    pub product_name: String,
    pub title: String,
    pub question: String,
    pub asked_at: String,
    pub answered: bool,
    pub answer: String,
    pub customer: String,
}

/// 고객 문의 조회 — GET /v1/pay-user/inquiries (최근 N일, 페이징)
pub async fn fetch_inquiries(creds: &Creds, days: i64) -> Result<Vec<FetchedInquiry>, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let now = Utc::now().with_timezone(&kst);
    let from = (now - Duration::days(days.clamp(1, 30)))
        .format("%Y-%m-%d")
        .to_string();
    let to = now.format("%Y-%m-%d").to_string();
    let mut out = Vec::new();
    for page in 1..=10 {
        let resp = client
            .get(format!("{}/v1/pay-user/inquiries", BASE))
            .query(&[
                ("startSearchDate", from.as_str()),
                ("endSearchDate", to.as_str()),
                ("page", &page.to_string()),
                ("size", "100"),
            ])
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("네이버 문의 조회 실패: {}", e))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(format!(
                "네이버 문의 조회 실패({}): {}",
                status,
                body["message"].as_str().unwrap_or(&body.to_string())
            ));
        }
        let root = if body["data"].is_object() {
            &body["data"]
        } else {
            &body
        };
        let empty = Vec::new();
        let contents = root["contents"].as_array().unwrap_or(&empty);
        if contents.is_empty() {
            break;
        }
        for c in contents {
            out.push(FetchedInquiry {
                inquiry_id: c["inquiryNo"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| c["inquiryNo"].as_str().unwrap_or("").to_string()),
                kind: "고객문의".into(),
                product_name: c["productName"].as_str().unwrap_or("").to_string(),
                title: c["title"].as_str().unwrap_or("").to_string(),
                question: c["inquiryContent"]
                    .as_str()
                    .or_else(|| c["content"].as_str())
                    .unwrap_or("")
                    .to_string(),
                asked_at: c["inquiryRegistrationDateTime"]
                    .as_str()
                    .or_else(|| c["createDate"].as_str())
                    .unwrap_or("")
                    .chars()
                    .take(19)
                    .collect(),
                answered: c["answered"].as_bool().unwrap_or(false),
                answer: c["answerContent"].as_str().unwrap_or("").to_string(),
                customer: c["customerId"]
                    .as_str()
                    .or_else(|| c["customerName"].as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
        let total_pages = root["totalPages"].as_i64().unwrap_or(1);
        if page >= total_pages {
            break;
        }
    }
    Ok(out)
}

/// 고객 문의 답변 등록 — POST /v1/pay-merchant/inquiries/{inquiryNo}/answer
pub async fn answer_inquiry(
    creds: &Creds,
    inquiry_id: &str,
    content: &str,
) -> Result<String, String> {
    let token = get_token(creds).await?;
    let resp = http()?
        .post(format!(
            "{}/v1/pay-merchant/inquiries/{}/answer",
            BASE,
            inquiry_id.trim()
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "answerContent": content }))
        .send()
        .await
        .map_err(|e| format!("네이버 답변 등록 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok("네이버 답변 등록 완료".into())
    } else {
        Err(format!(
            "네이버 답변 등록 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ))
    }
}

/// 판매자 주소록 조회 — 출고지(RELEASE)/반품·교환지(REFUND_OR_EXCHANGE) 주소록 ID 연결용.
/// 반환: {"outbound":[{code,name,address}], "return_centers":[...]} (쿠팡 list_places와 같은 형태)
pub async fn fetch_addressbooks(creds: &Creds) -> Result<Value, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let resp = client
        .get(format!(
            "{}/v1/seller/addressbooks-for-page?page=1&size=100",
            BASE
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| format!("네이버 주소록 조회 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 주소록 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    let empty = Vec::new();
    let books = body["addressBooks"]
        .as_array()
        .or_else(|| body["contents"].as_array())
        .or_else(|| body["data"]["addressBooks"].as_array())
        .unwrap_or(&empty);
    let entry = |b: &Value| -> Value {
        let no = b["addressBookNo"]
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_else(|| b["addressBookNo"].as_str().unwrap_or("").to_string());
        let addr_type = b["addressType"].as_str().unwrap_or("");
        serde_json::json!({
            "code": no,
            "name": format!("{}{}", b["name"].as_str().unwrap_or("(이름 없음)"),
                if addr_type.is_empty() { String::new() } else { format!(" [{}]", addr_type) }),
            "address": format!("{} {}",
                b["baseAddress"].as_str().unwrap_or(""),
                b["detailAddress"].as_str().unwrap_or("")).trim().to_string(),
        })
    };
    let mut outbound: Vec<Value> = Vec::new();
    let mut returns: Vec<Value> = Vec::new();
    for b in books {
        let t = b["addressType"].as_str().unwrap_or("");
        if t.contains("RELEASE") {
            outbound.push(entry(b));
        }
        if t.contains("REFUND") || t.contains("RETURN") || t.contains("EXCHANGE") {
            returns.push(entry(b));
        }
    }
    // 유형 매칭이 하나도 없으면 전체 목록을 양쪽에 보여줘 직접 고르게 한다
    if outbound.is_empty() {
        outbound = books.iter().map(&entry).collect();
    }
    if returns.is_empty() {
        returns = books.iter().map(&entry).collect();
    }
    Ok(serde_json::json!({ "outbound": outbound, "return_centers": returns }))
}

/// 업로드 전문 검증 — 네이버 커머스 API(v2/products) 규격 기준으로 필수값·형식·범위를 점검한다.
/// 반환: {"level": "error|warn|info", "path", "message"} 목록 (비어 있으면 통과)
pub fn validate_register_payload(payload: &Value) -> Vec<Value> {
    let mut issues: Vec<Value> = Vec::new();
    let mut push = |level: &str, path: &str, msg: String| {
        issues.push(serde_json::json!({ "level": level, "path": path, "message": msg }));
    };
    let p = &payload["originProduct"];
    let is_auto = |v: &Value| v.as_str().map_or(false, |s| s.starts_with('('));

    // 카테고리 — 리프 카테고리 ID 필수 (숫자)
    let cat = p["leafCategoryId"].as_str().unwrap_or("");
    if cat.contains("미설정") || cat.is_empty() {
        push(
            "error",
            "originProduct.leafCategoryId",
            "리프 카테고리가 없습니다 — 카테고리·가격에서 스마트스토어 카테고리를 선택하세요"
                .into(),
        );
    } else if !cat.chars().all(|c| c.is_ascii_digit()) {
        push(
            "error",
            "originProduct.leafCategoryId",
            format!("카테고리 ID는 숫자여야 합니다: {}", cat),
        );
    }
    // 상품명 — 1~100자 + 공통 규격(홍보문구·반복단어)
    let name = p["name"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        push(
            "error",
            "originProduct.name",
            "상품명이 비어 있습니다".into(),
        );
    } else if name.chars().count() > 100 {
        push(
            "error",
            "originProduct.name",
            format!("상품명 {}자 — 최대 100자", name.chars().count()),
        );
    }
    for (level, msg) in super::validate_product_name(name) {
        push(&level, "originProduct.name", msg);
    }
    // 판매가 — 10원 단위, 최소 100원
    let price = p["salePrice"].as_i64().unwrap_or(0);
    if price < 100 {
        push(
            "error",
            "originProduct.salePrice",
            format!("판매가 {}원 — 네이버는 100원 이상이어야 합니다", price),
        );
    } else if price % 10 != 0 {
        push(
            "error",
            "originProduct.salePrice",
            format!("판매가 {}원 — 10원 단위여야 합니다", price),
        );
    }
    // 대표이미지
    let rep = &p["images"]["representativeImage"]["url"];
    if rep.as_str().map_or(true, |s| s.trim().is_empty())
        || rep.as_str().map_or(false, |s| s.contains("이미지 없음"))
    {
        push(
            "error",
            "originProduct.images.representativeImage",
            "대표이미지가 없습니다 — 썸네일을 추가하세요".into(),
        );
    } else if is_auto(rep) {
        push(
            "info",
            "originProduct.images.representativeImage",
            "배포 시 네이버 이미지 저장소로 업로드되어 채워집니다".into(),
        );
    }
    // 상세페이지
    if p["detailContent"]
        .as_str()
        .map_or(true, |s| s.trim().is_empty())
    {
        push(
            "error",
            "originProduct.detailContent",
            "상세페이지 내용이 비어 있습니다".into(),
        );
    }
    // A/S 전화 — 필수
    let as_tel = p["detailAttribute"]["afterServiceInfo"]["afterServiceTelephoneNumber"]
        .as_str()
        .unwrap_or("");
    if as_tel.contains("미설정") || as_tel.is_empty() {
        push(
            "error",
            "detailAttribute.afterServiceInfo",
            "A/S 전화번호가 없습니다 — 마켓연동의 네이버 계정 설정(as_tel)에 저장하세요".into(),
        );
    }
    // 원산지 코드 — 숫자 (기본 0200037)
    let origin = p["detailAttribute"]["originAreaInfo"]["originAreaCode"]
        .as_str()
        .unwrap_or("");
    if !origin.is_empty() && !origin.chars().all(|c| c.is_ascii_digit()) {
        push(
            "warn",
            "detailAttribute.originAreaInfo",
            format!("원산지 코드가 숫자가 아닙니다: {}", origin),
        );
    }
    // 옵션그룹명 — 비어 있거나 중복이면 등록 거부
    if let Some(group_names) =
        p["detailAttribute"]["optionInfo"]["optionCombinationGroupNames"].as_object()
    {
        let mut seen_groups: Vec<String> = Vec::new();
        for (k, v) in group_names {
            let g = v.as_str().unwrap_or("").trim().to_string();
            if g.is_empty() {
                push(
                    "error",
                    "optionCombinationGroupNames",
                    format!("{} 그룹명이 비어 있습니다", k),
                );
            } else if seen_groups.contains(&g) {
                push(
                    "error",
                    "optionCombinationGroupNames",
                    format!("그룹명 중복: \"{}\" — 그룹 이름은 서로 달라야 합니다", g),
                );
            } else {
                seen_groups.push(g);
            }
        }
    }
    // 옵션 조합 — 옵션가 범위(판매가 대비 -50%~+100%), 옵션명 필수·25자 제한, 조합·관리코드 중복
    if let Some(combos) = p["detailAttribute"]["optionInfo"]["optionCombinations"].as_array() {
        if combos.is_empty() {
            push(
                "error",
                "detailAttribute.optionInfo",
                "optionInfo가 있는데 조합이 비어 있습니다".into(),
            );
        }
        let mut seen_codes: Vec<String> = Vec::new();
        let mut seen_combos: Vec<String> = Vec::new();
        for (i, c) in combos.iter().enumerate() {
            let path = format!("optionCombinations[{}]", i);
            let mut combo_key = String::new();
            for n in 1..=3 {
                if let Some(v) = c[format!("optionName{}", n)].as_str() {
                    if v.chars().count() > 25 {
                        push(
                            "error",
                            &path,
                            format!(
                                "옵션값 \"{}\" {}자 — 네이버 옵션값은 최대 25자",
                                v,
                                v.chars().count()
                            ),
                        );
                    }
                    combo_key.push_str(v);
                    combo_key.push('\u{241F}');
                }
            }
            if c["optionName1"]
                .as_str()
                .map_or(true, |s| s.trim().is_empty())
            {
                push("error", &path, "옵션값(optionName1)이 비어 있습니다".into());
            }
            if seen_combos.contains(&combo_key) {
                push(
                    "error",
                    &path,
                    "같은 옵션값 조합이 중복되었습니다 — 조합은 서로 달라야 합니다".into(),
                );
            }
            seen_combos.push(combo_key);
            let extra = c["price"].as_i64().unwrap_or(0);
            if price > 0 && (extra < -(price / 2) || extra > price) {
                push("warn", &path, format!(
                    "옵션 추가금 {}원 — 네이버 허용 범위(판매가의 -50%~+100%: {}~{}원)를 벗어나 등록이 거부될 수 있습니다",
                    extra, -(price / 2), price
                ));
            }
            if let Some(code) = c["sellerManagerCode"].as_str() {
                if seen_codes.contains(&code.to_string()) {
                    push(
                        "error",
                        &path,
                        format!("조합 SKU(sellerManagerCode) 중복: {}", code),
                    );
                }
                seen_codes.push(code.to_string());
            }
        }
        if combos.len() > 500 {
            push(
                "error",
                "detailAttribute.optionInfo",
                format!("옵션 조합 {}개 — 네이버 최대 500개", combos.len()),
            );
        }
    }
    // 태그 — 최대 10개, 공백 금지
    if let Some(tags) = p["detailAttribute"]["seoInfo"]["sellerTags"].as_array() {
        if tags.len() > 10 {
            push(
                "error",
                "detailAttribute.seoInfo",
                format!("태그 {}개 — 최대 10개", tags.len()),
            );
        }
        for t in tags {
            if t["text"].as_str().map_or(false, |s| s.contains(' ')) {
                push(
                    "error",
                    "detailAttribute.seoInfo",
                    format!("태그에 공백 포함: {}", t["text"]),
                );
            }
        }
    }
    // 배송 정보 — 없으면 계정 기본 출고지/반품지 필요
    if p["deliveryInfo"].is_null() {
        push("warn", "originProduct.deliveryInfo", "출고지/반품지(outbound_location_id·return_address_id)가 없어 배송 정보가 생략됩니다 — 마켓연동에서 저장하세요".into());
    }

    // ── 권장 규칙 (네이버 쇼핑 검색 SEO 가이드) ──
    if name.chars().count() > 50 {
        push("guide", "originProduct.name", format!(
            "상품명 {}자 — 네이버는 50자 이내를 권장합니다 (브랜드+제품명+핵심속성 순서, 검색 노출에 유리)",
            name.chars().count()
        ));
    }
    let special_count = name
        .chars()
        .filter(|c| "!@#$%^&*=+~{}|;:'\"?/\\".contains(*c))
        .count();
    if special_count > 0 {
        push(
            "guide",
            "originProduct.name",
            format!(
                "상품명에 특수문자 {}개 — 네이버 SEO 가이드는 특수문자·기호 사용 자제를 권장합니다",
                special_count
            ),
        );
    }
    if p["detailAttribute"]["seoInfo"].is_null() {
        push(
            "guide",
            "detailAttribute.seoInfo",
            "검색 태그가 없습니다 — 태그(최대 10개)를 채우면 검색 노출에 도움이 됩니다".into(),
        );
    }
    if p["detailAttribute"]["naverShoppingSearchInfo"].is_null() {
        push(
            "guide",
            "detailAttribute.naverShoppingSearchInfo",
            "브랜드·제조사가 없습니다 — 입력하면 네이버쇼핑 매칭·노출에 유리합니다".into(),
        );
    }
    if p["detailContent"]
        .as_str()
        .map_or(false, |s| !s.trim().is_empty() && s.chars().count() < 300)
    {
        push(
            "guide",
            "originProduct.detailContent",
            "상세페이지 내용이 짧습니다 — 이미지·설명을 보강하면 전환율과 품질지수에 도움이 됩니다"
                .into(),
        );
    }
    if p["images"]["optionalImages"]
        .as_array()
        .map_or(true, |a| a.is_empty())
    {
        push(
            "guide",
            "originProduct.images",
            "추가 이미지가 없습니다 — 네이버는 대표 외 추가 이미지(최대 9장) 등록을 권장합니다"
                .into(),
        );
    }
    issues
}

/// 등록 전 필수값 검사 (REG-003) — 어떤 HTTP 요청도 보내기 전에 실패시킨다.
/// 성공하면 (리프 카테고리 ID, A/S 전화번호)를 돌려준다.
pub fn preflight_register<'a>(
    creds: &'a Creds,
    listing: &NewListing,
) -> Result<(&'a str, &'a str), String> {
    let category_id = need(creds, "category_id", "네이버 리프 카테고리 ID(category_id)")?;
    let as_tel = need(creds, "as_tel", "A/S 전화번호(as_tel)")?;
    if listing.image_url.trim().is_empty() {
        return Err(
            "상품 썸네일(대표이미지 URL)이 없습니다. 상품관리 > 상세에서 설정해 주세요.".into(),
        );
    }
    Ok((category_id, as_tel))
}

/// 상품등록: POST /v2/products
/// 계정 등록 기본값(creds): category_id(리프 카테고리, 필수), as_tel(A/S 전화, 필수),
/// origin_area_code(원산지 6자리, 기본 0200037)
pub async fn register_product(
    creds: &Creds,
    listing: &NewListing,
) -> Result<RegisteredProduct, String> {
    let (category_id, as_tel) = preflight_register(creds, listing)?;

    let token = get_token(creds).await?;
    let client = http()?;
    let uploaded = upload_image(&client, &token, listing.image_url.trim()).await?;
    let mut optional_images = Vec::new();
    for image_url in listing.additional_images.iter().take(9) {
        let url = upload_image(&client, &token, image_url).await?;
        optional_images.push(serde_json::json!({ "url": url }));
    }

    // 태그 규칙: 공백 제거·중복 제외·최대 10개 → 제한 태그는 API로 미리 걸러낸다 (검사 실패 시 그대로 진행)
    let mut seller_tags = sanitize_seller_tags(&listing.keywords);
    if let Ok(bad) = check_restricted_tags(creds, &seller_tags).await {
        if !bad.is_empty() {
            seller_tags.retain(|k| !bad.contains(k));
        }
    }

    let payload = build_register_payload(
        creds,
        listing,
        category_id,
        as_tel,
        &uploaded,
        &optional_images,
        &seller_tags,
    );

    let resp = client
        .post(format!("{}/v2/products", BASE))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("네이버 상품등록 요청 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let invalid = body["invalidInputs"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v["message"].as_str())
                    .collect::<Vec<_>>()
                    .join(" / ")
            })
            .unwrap_or_default();
        return Err(format!(
            "네이버 상품등록 실패({}): {} {}",
            status,
            body["message"].as_str().unwrap_or(""),
            invalid
        ));
    }

    let channel_no = body["smartstoreChannelProductNo"]
        .as_i64()
        .map(|v| v.to_string());
    Ok(RegisteredProduct {
        message: format!(
            "네이버 등록 성공 (채널상품번호 {})",
            channel_no.clone().unwrap_or_else(|| "미반환".into())
        ),
        market_product_no: channel_no,
    })
}

/// SKU(판매자관리코드 또는 채널상품번호)로 originProductNo 해석


/// 검색 결과에서 요청한 채널상품번호(또는 원상품번호)를 실제로 가진 원상품을 고른다.
/// 네이버 검색 API가 필터를 무시하고 전체 목록을 돌려주는 경우가 있어,
/// 첫 결과를 그대로 쓰면 "가장 최근 등록 상품"을 조작하게 된다 (2026-07-27 실계정 확인).
fn pick_origin_by_number(rows: &[Value], number: i64) -> Option<i64> {
    let by_channel = rows.iter().find(|c| {
        c["channelProducts"].as_array().map_or(false, |channels| {
            channels
                .iter()
                .any(|ch| ch["channelProductNo"].as_i64() == Some(number))
        })
    });
    if let Some(no) = by_channel.and_then(|c| c["originProductNo"].as_i64()) {
        return Some(no);
    }
    // 원상품번호를 그대로 넘긴 경우도 지원한다
    rows.iter()
        .find(|c| c["originProductNo"].as_i64() == Some(number))
        .and_then(|c| c["originProductNo"].as_i64())
}

/// 판매자 관리코드로 원상품을 고른다.
/// 응답이 관리코드를 실어 보내면 정확히 일치할 때만, 비워 보내면 결과가 1건일 때만 인정한다.
fn pick_origin_by_seller_code(rows: &[Value], code: &str) -> Option<i64> {
    if let Some(no) = rows
        .iter()
        .find(|c| c["sellerManagementCode"].as_str() == Some(code))
        .and_then(|c| c["originProductNo"].as_i64())
    {
        return Some(no);
    }
    let codes_missing = rows
        .iter()
        .all(|c| c["sellerManagementCode"].as_str().unwrap_or("").is_empty());
    if codes_missing && rows.len() == 1 {
        return rows[0]["originProductNo"].as_i64();
    }
    None
}

async fn resolve_origin_no(
    client: &reqwest::Client,
    token: &str,
    sku: &str,
) -> Result<i64, String> {
    if let Some(origin_no) = sku
        .strip_prefix("op-")
        .and_then(|value| value.parse::<i64>().ok())
    {
        return Ok(origin_no);
    }
    // 검색 API가 필터를 무시하고 전체 목록(최신순)을 돌려주는 경우가 있다.
    // 첫 결과를 그대로 쓰면 "가장 최근 등록 상품"을 조작하게 되므로,
    // 요청한 식별자를 실제로 가진 항목만 채택한다. (2026-07-27 실계정에서 확인된 오조작 원인)
    let contents = |body: &Value| -> Vec<Value> {
        let root = if body["data"].is_object() {
            body["data"].clone()
        } else {
            body.clone()
        };
        root["contents"].as_array().cloned().unwrap_or_default()
    };

    // 1) 채널상품번호(숫자) — 응답의 channelProducts에 그 번호가 실제로 들어 있는 항목만 인정
    if let Ok(num) = sku.parse::<i64>() {
        let resp = client
            .post(format!("{}/v1/products/search", BASE))
            .bearer_auth(token)
            .json(&serde_json::json!({ "channelProductNos": [num], "page": 1, "size": 50 }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if resp.status().is_success() {
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if let Some(no) = pick_origin_by_number(&contents(&body), num) {
                return Ok(no);
            }
        }
    }

    // 2) 판매자 관리코드 검색 — 관리코드가 응답에 실려 오면 정확히 일치할 때만 인정하고,
    //    응답이 관리코드를 비워 보내면 결과가 정확히 1건일 때만 믿는다.
    let resp = client
        .post(format!("{}/v1/products/search", BASE))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "searchKeywordType": "SELLER_CODE",
            "sellerManagementCode": sku,
            "page": 1, "size": 10
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if let Some(no) = pick_origin_by_seller_code(&contents(&body), sku) {
            return Ok(no);
        }
    }

    Err(format!(
        "네이버에서 SKU '{}'에 해당하는 상품을 찾지 못했습니다 (판매자관리코드 또는 채널상품번호 확인)",
        sku
    ))
}

/// change-status 호출 (재고/판매상태 부분 수정)
async fn change_status(creds: &Creds, sku: &str, body: Value) -> Result<String, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .put(format!(
            "{}/v1/products/origin-products/{}/change-status",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!("네이버 반영 완료 (원상품 {})", origin_no))
    } else {
        Err(format!(
            "네이버 상태 변경 실패({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

/// 재고 반영 — 0이면 품절(OUTOFSTOCK), 아니면 SALE + 수량
/// 주의: 조합형 옵션 상품은 상품 단위 재고가 무시됨(옵션 합산)
pub async fn push_stock(creds: &Creds, sku: &str, stock: i64) -> Result<String, String> {
    if stock <= 0 {
        // 품절은 change-status로 (statusType만 허용)
        return change_status(
            creds,
            sku,
            serde_json::json!({ "statusType": "OUTOFSTOCK" }),
        )
        .await;
    }
    // 재고 수량은 change-status가 받지 않으므로 원상품 조회 후 stockQuantity만 바꿔 전체 수정(PUT)
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .get(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let mut body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 상품 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    if !body["originProduct"].is_object() {
        return Err(format!(
            "네이버 상품 조회 응답 형식이 예상과 다릅니다: {}",
            body
        ));
    }
    body["originProduct"]["stockQuantity"] = serde_json::json!(stock);
    if body["originProduct"]["statusType"].as_str() == Some("OUTOFSTOCK") {
        body["originProduct"]["statusType"] = serde_json::json!("SALE");
    }
    if body["originProduct"]["deliveryInfo"]["deliveryType"].as_str() == Some("DELIVERY")
        && body["originProduct"]["deliveryInfo"]["deliveryCompany"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    {
        body["originProduct"]["deliveryInfo"]["deliveryCompany"] = serde_json::json!(creds
            .get("delivery_company")
            .map(String::as_str)
            .unwrap_or("CJGLS"));
    }
    if body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"].is_null() {
        body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"] =
            serde_json::json!(false);
    }
    let payload = serde_json::json!({
        "originProduct": body["originProduct"],
        "smartstoreChannelProduct": if body["smartstoreChannelProduct"].is_object() {
            body["smartstoreChannelProduct"].clone()
        } else {
            serde_json::json!({ "naverShoppingRegistration": false, "channelProductDisplayStatusType": "ON" })
        }
    });
    let resp = client
        .put(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!(
            "네이버 재고 {}개 반영 (원상품 {})",
            stock, origin_no
        ))
    } else {
        Err(format!(
            "네이버 재고 변경 실패({}): {} · invalidInputs={}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string()),
            out["invalidInputs"]
        ))
    }
}

/// 판매중지 / 판매재개
pub async fn set_selling(creds: &Creds, sku: &str, on: bool) -> Result<String, String> {
    let body = serde_json::json!({ "statusType": if on { "SALE" } else { "SUSPENSION" } });
    change_status(creds, sku, body).await
}

/// 등록상품 상태 + 원상품번호 조회 — (상태명, originProductNo).
/// 원상품번호는 가격/재고/상태 조작 때마다 검색으로 해석하므로 저장해 두면 빨라진다.
pub async fn product_status(creds: &Creds, sku: &str) -> Result<(String, Option<String>), String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .get(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    let status = body["originProduct"]["statusType"]
        .as_str()
        .unwrap_or("(상태 미확인)")
        .to_string();
    let status_kr = match status.as_str() {
        "SALE" => "판매중".to_string(),
        "SUSPENSION" => "판매중지".to_string(),
        "OUTOFSTOCK" => "품절".to_string(),
        "WAIT" => "판매대기".to_string(),
        other => other.to_string(),
    };
    Ok((status_kr, Some(origin_no.to_string())))
}

/// 스마트스토어 실제 재고 스냅샷 — 원상품 재고와 옵션 조합별 재고를 함께 반환한다.
/// 옵션 상품은 품절 위험 기준인 combinations 재고 최솟값을 대표 stock으로 사용하고, 옵션이 없으면 originProduct.stockQuantity를 쓴다.
pub async fn inventory_snapshot(creds: &Creds, sku: &str) -> Result<Value, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .get(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let http_status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !http_status.is_success() {
        return Err(format!(
            "네이버 재고 조회 실패({}): {}",
            http_status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    let origin = &body["originProduct"];
    let combinations = origin["detailAttribute"]["optionInfo"]["optionCombinations"]
        .as_array()
        .or_else(|| origin["detailAttribute"]["optionInfo"]["combinations"].as_array());
    let mut items = Vec::new();
    if let Some(rows) = combinations {
        for row in rows {
            let stock = row["stockQuantity"].as_i64().unwrap_or(0);
            let name = (1..=3)
                .filter_map(|i| row[format!("optionName{}", i)].as_str())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" / ");
            items.push(serde_json::json!({ "name": name, "stock": stock }));
        }
    }
    let stock = if items.is_empty() {
        origin["stockQuantity"].as_i64().unwrap_or(0)
    } else {
        items
            .iter()
            .filter_map(|v| v["stock"].as_i64())
            .min()
            .unwrap_or(0)
    };
    Ok(serde_json::json!({
        "stock": stock,
        "price": origin["salePrice"].as_i64().unwrap_or(0),
        "origin_product_no": origin_no,
        "items": items,
    }))
}

/// 원상품의 옵션 조합 연결고리 — (조합 SKU(sellerManagerCode), 조합 id, 옵션명 조합, 추가금, 재고).
/// 마켓 쪽 옵션 변경 추적과 옵션 단위 조작의 기준점으로 저장된다.
pub async fn option_links(
    creds: &Creds,
    sku: &str,
) -> Result<Vec<(String, String, String, i64, i64)>, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .get(format!("{}/v2/products/origin-products/{}", BASE, origin_no))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    let mut out = Vec::new();
    if let Some(arr) = body["originProduct"]["detailAttribute"]["optionInfo"]["optionCombinations"].as_array() {
        for c in arr {
            let id = c["id"].as_i64().map(|v| v.to_string()).unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let combo_sku = c["sellerManagerCode"].as_str().unwrap_or("").to_string();
            let names = ["optionName1", "optionName2", "optionName3"]
                .iter()
                .filter_map(|k| c[*k].as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            let price = c["price"].as_i64().unwrap_or(-1);
            let stock = c["stockQuantity"].as_i64().unwrap_or(-1);
            out.push((combo_sku, id, names, price, stock));
        }
    }
    Ok(out)
}

/// 기존 원상품 전체 수정(PUT) — 등록과 동일한 전문을 만들어 상세페이지·옵션·이미지까지 반영한다.
/// 가격·재고만 바꿀 때는 push_price/push_stock이 빠르고, 이 함수는 상세·옵션 수정용이다.
pub async fn update_listing(creds: &Creds, sku: &str, listing: &NewListing) -> Result<String, String> {
    let category_id = need(creds, "category_id", "네이버 리프 카테고리 ID(category_id)")?;
    let as_tel = need(creds, "as_tel", "A/S 전화번호(as_tel)")?;
    if listing.image_url.trim().is_empty() {
        return Err(
            "상품 썸네일(대표이미지 URL)이 없습니다. 상품관리 > 상세에서 설정해 주세요.".into(),
        );
    }
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let uploaded = upload_image(&client, &token, listing.image_url.trim()).await?;
    let mut optional_images = Vec::new();
    for image_url in listing.additional_images.iter().take(9) {
        let url = upload_image(&client, &token, image_url).await?;
        optional_images.push(serde_json::json!({ "url": url }));
    }
    let mut seller_tags = sanitize_seller_tags(&listing.keywords);
    if let Ok(bad) = check_restricted_tags(creds, &seller_tags).await {
        if !bad.is_empty() {
            seller_tags.retain(|k| !bad.contains(k));
        }
    }
    let payload = build_register_payload(
        creds,
        listing,
        category_id,
        as_tel,
        &uploaded,
        &optional_images,
        &seller_tags,
    );
    let resp = client
        .put(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!("네이버 상세·옵션 반영 완료 (원상품 {})", origin_no))
    } else {
        Err(format!(
            "네이버 수정 실패({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

/// 상품 삭제 — 원상품 삭제 (연결된 채널상품 포함)
pub async fn delete_product(creds: &Creds, sku: &str) -> Result<String, String> {
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .delete(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!("네이버 상품 삭제 완료 (원상품 {})", origin_no))
    } else {
        Err(format!(
            "네이버 삭제 실패({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

/// 정가와 할인가를 함께 변경한다. 네이버 정가는 originProduct.salePrice,
/// 할인가 차액은 customerBenefit.immediateDiscountPolicy에 원 단위로 저장한다.
pub async fn push_prices(
    creds: &Creds,
    sku: &str,
    price: i64,
    sale_price: i64,
) -> Result<String, String> {
    if price < 10 {
        return Err("판매가는 10원 이상이어야 합니다".into());
    }
    if sale_price != 0 && (sale_price < 10 || sale_price >= price) {
        return Err("할인가는 0원이거나 판매가보다 작은 10원 이상이어야 합니다".into());
    }
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    let resp = client
        .get(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let mut body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() || !body["originProduct"].is_object() {
        return Err(format!("네이버 상품 조회 실패({}): {}", status, body));
    }
    body["originProduct"]["salePrice"] = serde_json::json!(price);
    if sale_price > 0 {
        body["originProduct"]["customerBenefit"]["immediateDiscountPolicy"] = serde_json::json!({
            "discountMethod": { "value": price - sale_price, "unitType": "WON" }
        });
    } else if let Some(benefit) = body["originProduct"]["customerBenefit"].as_object_mut() {
        benefit.remove("immediateDiscountPolicy");
    }
    if body["originProduct"]["deliveryInfo"]["deliveryType"].as_str() == Some("DELIVERY")
        && body["originProduct"]["deliveryInfo"]["deliveryCompany"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    {
        body["originProduct"]["deliveryInfo"]["deliveryCompany"] = serde_json::json!(creds
            .get("delivery_company")
            .map(String::as_str)
            .unwrap_or("CJGLS"));
    }
    if body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"].is_null() {
        body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"] =
            serde_json::json!(false);
    }
    let payload = serde_json::json!({
        "originProduct": body["originProduct"],
        "smartstoreChannelProduct": if body["smartstoreChannelProduct"].is_object() {
            body["smartstoreChannelProduct"].clone()
        } else {
            serde_json::json!({ "naverShoppingRegistration": false, "channelProductDisplayStatusType": "ON" })
        }
    });
    let resp = client
        .put(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!(
            "네이버 판매가 {}원 · 할인가 {} 반영 완료",
            price,
            if sale_price > 0 {
                format!("{}원", sale_price)
            } else {
                "없음".into()
            }
        ))
    } else {
        Err(format!(
            "네이버 가격 반영 실패({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

/// 판매가 변경 — 네이버는 부분수정 API가 없어 원상품 조회 후 salePrice만 바꿔 전체 수정(PUT)한다.
pub async fn push_price(creds: &Creds, sku: &str, price: i64) -> Result<String, String> {
    if price < 10 {
        return Err("판매가는 10원 이상이어야 합니다".into());
    }
    let token = get_token(creds).await?;
    let client = http()?;
    let origin_no = resolve_origin_no(&client, &token, sku).await?;
    // 1) 현재 원상품 전체 조회
    let resp = client
        .get(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let mut body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "네이버 상품 조회 실패({}): {}",
            status,
            body["message"].as_str().unwrap_or(&body.to_string())
        ));
    }
    if !body["originProduct"].is_object() {
        return Err(format!(
            "네이버 상품 조회 응답 형식이 예상과 다릅니다: {}",
            body
        ));
    }
    // 2) salePrice만 교체해 전체 수정
    body["originProduct"]["salePrice"] = serde_json::json!(price);
    // M-10: 기존 즉시할인(WON 절대금액)이 새 판매가 이상이면 무효(할인가<10 또는 음수)가 되어
    // PUT이 거부되므로, WON 할인은 새 판매가 미만으로 클램프한다(% 할인은 항상 유효).
    {
        let policy = &mut body["originProduct"]["customerBenefit"]["immediateDiscountPolicy"];
        if policy["discountMethod"]["unitType"].as_str() == Some("WON") {
            let cur = policy["discountMethod"]["value"].as_i64().unwrap_or(0);
            if cur >= price {
                policy["discountMethod"]["value"] = serde_json::json!((price - 10).max(0));
            }
        }
    }
    if body["originProduct"]["deliveryInfo"]["deliveryType"].as_str() == Some("DELIVERY")
        && body["originProduct"]["deliveryInfo"]["deliveryCompany"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    {
        body["originProduct"]["deliveryInfo"]["deliveryCompany"] = serde_json::json!(creds
            .get("delivery_company")
            .map(String::as_str)
            .unwrap_or("CJGLS"));
    }
    if body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"].is_null() {
        body["originProduct"]["detailAttribute"]["unitCapacity"]["unitPriceYn"] =
            serde_json::json!(false);
    }
    let payload = serde_json::json!({
        "originProduct": body["originProduct"],
        "smartstoreChannelProduct": if body["smartstoreChannelProduct"].is_object() {
            body["smartstoreChannelProduct"].clone()
        } else {
            serde_json::json!({ "naverShoppingRegistration": false, "channelProductDisplayStatusType": "ON" })
        }
    });
    let resp = client
        .put(format!(
            "{}/v2/products/origin-products/{}",
            BASE, origin_no
        ))
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(format!(
            "네이버 판매가 {}원 반영 (원상품 {})",
            price, origin_no
        ))
    } else {
        Err(format!(
            "네이버 판매가 변경 실패({}): {} · invalidInputs={}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string()),
            out["invalidInputs"]
        ))
    }
}

fn map_status(code: &str) -> String {
    match code {
        "PAYMENT_WAITING" => "신규주문",
        "PAYED" => "신규주문",
        "DELIVERING" => "배송중",
        "DELIVERED" => "배송완료",
        "PURCHASE_DECIDED" => "배송완료",
        "EXCHANGED" => "배송완료",
        "CANCELED" | "CANCELED_BY_NOPAYMENT" => "취소완료",
        "RETURNED" => "취소완료",
        other => return other.to_string(),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 네이버 공식 문서의 전자서명 테스트 벡터
    #[test]
    fn sign_matches_official_vector() {
        let sign = make_sign(
            "aaaabbbbcccc",
            "$2a$10$abcdefghijklmnopqrstuv",
            1643961623299,
        )
        .expect("서명 생성 실패");
        assert_eq!(
            sign,
            "JDJhJDEwJGFiY2RlZmdoaWprbG1ub3BxcnN0dXVCVldZSk42T0VPdEx1OFY0cDQxa2IuTnpVaUEzbmsy"
        );
    }

    #[test]
    fn channel_product_reads_numeric_string_price_and_stock() {
        let product = parse_channel_product(
            &serde_json::json!({
                "name": "문자열 가격 상품",
                "salePrice": "12,340",
                "stockQuantity": "7",
                "channelProductNo": 42
            }),
            "99",
        );
        assert_eq!(product.price, 12_340);
        assert_eq!(product.stock, 7);
    }

    #[test]
    fn channel_product_falls_back_to_original_price() {
        let product = parse_channel_product(
            &serde_json::json!({
                "name": "정가만 있는 상품",
                "originalPrice": "25,000",
                "stockQuantity": 1,
                "channelProductNo": "42"
            }),
            "99",
        );
        assert_eq!(product.price, 25_000);
    }

    #[test]
    fn register_payload_without_options_omits_option_info() {
        let listing = NewListing {
            name: "단품 상품".into(),
            sku: "SINGLE-1".into(),
            price: 10_000,
            stock: 5,
            image_url: "https://img.example.com/a.jpg".into(),
            detail_html: "<p>상세</p>".into(),
            brand: String::new(),
            manufacturer: String::new(),
            keywords: vec![],
            additional_images: vec![],
            option_groups: vec![],
            option_combos: vec![],
            sale_price: 0,
        };
        let payload = build_register_payload(
            &Creds::new(),
            &listing,
            "50000000",
            "010-0000-0000",
            "https://img.example.com/uploaded.jpg",
            &[],
            &[],
        );
        assert!(payload["originProduct"]["detailAttribute"]["optionInfo"].is_null());
        assert_eq!(payload["originProduct"]["stockQuantity"], 5);
        assert_eq!(payload["originProduct"]["sellerManagementCode"], "SINGLE-1");
    }


    /// UT-P2-003 (KEY-001): 태그는 공백 제거·중복 제외·최대 10개 규칙을 지키고 순서가 안정적이다.
    #[test]
    fn seller_tags_are_normalized_deduplicated_and_capped() {
        let tags = |list: &[&str]| -> Vec<String> {
            sanitize_seller_tags(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };

        // 공백은 제거하고 등장 순서를 유지한다
        assert_eq!(
            tags(&["여름 티셔츠", "  반팔  ", "린넨"]),
            vec!["여름티셔츠", "반팔", "린넨"]
        );
        // 공백 제거 후 같아지는 태그는 중복으로 본다
        assert_eq!(tags(&["여름 티셔츠", "여름티셔츠", "여름  티셔츠"]), vec!["여름티셔츠"]);
        // 빈 값·공백만 있는 값은 제외
        assert!(tags(&["", "   ", "\t\n"]).is_empty());
        // 최대 10개 — 11번째부터 버린다
        let many: Vec<String> = (1..=15).map(|i| format!("키워드{i}")).collect();
        let capped = sanitize_seller_tags(&many);
        assert_eq!(capped.len(), 10);
        assert_eq!(capped[0], "키워드1");
        assert_eq!(capped[9], "키워드10");
        // 같은 입력은 항상 같은 결과 (순서 안정)
        assert_eq!(sanitize_seller_tags(&many), capped);
    }


    /// 실계정 회귀 (2026-07-27): 검색 API가 필터를 무시하고 전체 목록을 돌려줘도
    /// 요청한 상품이 아닌 "가장 최근 등록 상품"을 골라서는 안 된다.
    #[test]
    fn origin_resolution_never_picks_an_unrelated_product() {
        // 실제 응답 형태 — channelProductNos 필터가 무시되어 최신순 전체가 왔다
        let rows: Vec<Value> = vec![
            serde_json::json!({
                "originProductNo": 13624558042i64,
                "sellerManagementCode": "",
                "channelProducts": [{ "channelProductNo": 13684744276i64 }]
            }),
            serde_json::json!({
                "originProductNo": 13624550519i64,
                "sellerManagementCode": "",
                "channelProducts": [{ "channelProductNo": 13684736644i64 }]
            }),
            serde_json::json!({
                "originProductNo": 13618698711i64,
                "sellerManagementCode": "",
                "channelProducts": [{ "channelProductNo": 13678836917i64 }]
            }),
        ];

        // 목록 순서와 무관하게 요청한 채널상품의 원상품을 고른다
        assert_eq!(pick_origin_by_number(&rows, 13684744276), Some(13624558042));
        assert_eq!(pick_origin_by_number(&rows, 13684736644), Some(13624550519));
        assert_eq!(pick_origin_by_number(&rows, 13678836917), Some(13618698711));

        // 목록에 없는 번호면 첫 결과로 대충 고르지 않고 실패한다
        assert_eq!(pick_origin_by_number(&rows, 99999999999), None);
        assert_eq!(pick_origin_by_number(&[], 13684744276), None);

        // 원상품번호를 직접 넘긴 경우도 해석한다
        assert_eq!(pick_origin_by_number(&rows, 13624550519), Some(13624550519));

        // 한 원상품에 채널상품이 여러 개인 경우도 정확히 매칭한다
        let multi = vec![serde_json::json!({
            "originProductNo": 100i64,
            "channelProducts": [
                { "channelProductNo": 201i64 },
                { "channelProductNo": 202i64 }
            ]
        })];
        assert_eq!(pick_origin_by_number(&multi, 202), Some(100));
        assert_eq!(pick_origin_by_number(&multi, 203), None);
    }

    /// 실계정 회귀 (2026-07-27): 관리코드 검색도 정확히 일치할 때만 인정한다.
    #[test]
    fn seller_code_resolution_requires_an_exact_match() {
        let rows: Vec<Value> = vec![
            serde_json::json!({ "originProductNo": 1i64, "sellerManagementCode": "TESTN-0726" }),
            serde_json::json!({ "originProductNo": 2i64, "sellerManagementCode": "TESTN-0727" }),
        ];
        assert_eq!(pick_origin_by_seller_code(&rows, "TESTN-0727"), Some(2));
        // 부분 일치·다른 코드는 인정하지 않는다
        assert_eq!(pick_origin_by_seller_code(&rows, "TESTN"), None);
        assert_eq!(pick_origin_by_seller_code(&rows, "TESTN-0728"), None);
        assert_eq!(pick_origin_by_seller_code(&[], "TESTN-0727"), None);

        // 응답이 관리코드를 비워 보내면 결과가 정확히 1건일 때만 믿는다
        let blank_single = vec![serde_json::json!({ "originProductNo": 7i64, "sellerManagementCode": "" })];
        assert_eq!(pick_origin_by_seller_code(&blank_single, "ANY"), Some(7));
        let blank_many = vec![
            serde_json::json!({ "originProductNo": 7i64, "sellerManagementCode": "" }),
            serde_json::json!({ "originProductNo": 8i64, "sellerManagementCode": "" }),
        ];
        assert_eq!(
            pick_origin_by_seller_code(&blank_many, "ANY"),
            None,
            "여러 건이면 무엇이 맞는지 알 수 없으므로 고르지 않는다"
        );
    }

    fn sample_listing() -> NewListing {
        NewListing {
            name: "테스트 상품".into(),
            sku: "SKU-1".into(),
            price: 10_000,
            stock: 5,
            image_url: "https://img.example.com/a.jpg".into(),
            detail_html: "<p>상세</p>".into(),
            brand: String::new(),
            manufacturer: String::new(),
            keywords: vec![],
            additional_images: vec![],
            option_groups: vec![],
            option_combos: vec![],
            sale_price: 0,
        }
    }

    fn full_creds() -> Creds {
        let mut c = Creds::new();
        c.insert("category_id".into(), "50000000".into());
        c.insert("as_tel".into(), "010-1234-5678".into());
        c
    }

    /// UT-P0-010 (REG-003): 필수값이 빠지면 HTTP 요청 전에 어떤 값이 없는지 명시하고 실패한다.
    /// preflight는 네트워크를 쓰지 않는 순수 함수라 API 호출 수는 정의상 0이다.
    #[test]
    fn register_preflight_rejects_each_missing_requirement_before_any_request() {
        // 정상 조합은 통과하고 필요한 값을 그대로 돌려준다
        let creds = full_creds();
        let listing = sample_listing();
        assert_eq!(
            preflight_register(&creds, &listing).unwrap(),
            ("50000000", "010-1234-5678")
        );

        // 카테고리 누락·공백
        for value in ["", "   "] {
            let mut creds = full_creds();
            creds.insert("category_id".into(), value.into());
            let err = preflight_register(&creds, &listing).unwrap_err();
            assert!(err.contains("category_id"), "{err}");
        }
        let mut creds = full_creds();
        creds.remove("category_id");
        assert!(preflight_register(&creds, &listing)
            .unwrap_err()
            .contains("category_id"));

        // A/S 전화 누락
        let mut creds = full_creds();
        creds.remove("as_tel");
        assert!(preflight_register(&creds, &listing)
            .unwrap_err()
            .contains("as_tel"));

        // 대표이미지 누락
        let mut no_image = sample_listing();
        no_image.image_url = "  ".into();
        assert!(preflight_register(&full_creds(), &no_image)
            .unwrap_err()
            .contains("썸네일"));
    }

    /// UT-P0-010 (REG-003): payload validator가 카테고리·상품명·가격·이미지·상세·A/S·배송지
    /// 누락을 각각 구분해 보고한다.
    #[test]
    fn payload_validator_reports_each_missing_required_field() {
        let has = |issues: &[serde_json::Value], level: &str, needle: &str| {
            issues.iter().any(|i| {
                i["level"] == level && i["message"].as_str().unwrap_or("").contains(needle)
            })
        };

        // 모두 비어 있는 최악의 payload
        let empty = serde_json::json!({ "originProduct": {} });
        let issues = validate_register_payload(&empty);
        assert!(has(&issues, "error", "리프 카테고리가 없습니다"));
        assert!(has(&issues, "error", "상품명이 비어 있습니다"));
        assert!(has(&issues, "error", "판매가"));
        assert!(has(&issues, "error", "대표이미지가 없습니다"));
        assert!(has(&issues, "error", "상세페이지 내용이 비어 있습니다"));
        assert!(has(&issues, "error", "A/S 전화번호가 없습니다"));
        assert!(has(&issues, "warn", "출고지/반품지"));

        // 형식 오류 — 숫자가 아닌 카테고리, 10원 단위 위반
        let bad_format = serde_json::json!({
            "originProduct": {
                "leafCategoryId": "카테고리-A",
                "name": "정상 상품명",
                "salePrice": 10_005,
                "images": { "representativeImage": { "url": "https://img/a.jpg" } },
                "detailContent": "상세".repeat(200),
                "detailAttribute": {
                    "afterServiceInfo": { "afterServiceTelephoneNumber": "010-1111-2222" },
                    "originAreaInfo": { "originAreaCode": "한국" }
                },
                "deliveryInfo": { "deliveryType": "DELIVERY" }
            }
        });
        let issues = validate_register_payload(&bad_format);
        assert!(has(&issues, "error", "카테고리 ID는 숫자여야"));
        assert!(has(&issues, "error", "10원 단위"));
        assert!(has(&issues, "warn", "원산지 코드가 숫자가 아닙니다"));
        assert!(!has(&issues, "warn", "출고지/반품지"));

        // 정상 payload에는 error가 하나도 없어야 한다 (guide/info는 허용)
        let good = serde_json::json!({
            "originProduct": {
                "leafCategoryId": "50000000",
                "name": "브랜드 정상 상품명",
                "salePrice": 12_000,
                "images": {
                    "representativeImage": { "url": "https://img/a.jpg" },
                    "optionalImages": [{ "url": "https://img/b.jpg" }]
                },
                "detailContent": "상세".repeat(200),
                "detailAttribute": {
                    "afterServiceInfo": { "afterServiceTelephoneNumber": "010-1111-2222" },
                    "originAreaInfo": { "originAreaCode": "0200037" },
                    "seoInfo": { "sellerTags": [{ "text": "키워드" }] },
                    "naverShoppingSearchInfo": { "brandName": "브랜드" }
                },
                "deliveryInfo": { "deliveryType": "DELIVERY" }
            }
        });
        let errors: Vec<_> = validate_register_payload(&good)
            .into_iter()
            .filter(|i| i["level"] == "error")
            .collect();
        assert!(errors.is_empty(), "정상 payload인데 오류: {errors:?}");
    }

    /// UT-P0-010 (REG-003): 옵션 규칙 위반(빈 그룹명·중복 조합·25자 초과·중복 SKU·500개 초과)을
    /// 각각 오류로 잡는다.
    #[test]
    fn payload_validator_enforces_naver_option_rules() {
        let payload = serde_json::json!({
            "originProduct": {
                "leafCategoryId": "50000000",
                "name": "옵션 상품",
                "salePrice": 10_000,
                "images": { "representativeImage": { "url": "https://img/a.jpg" } },
                "detailContent": "상세".repeat(200),
                "detailAttribute": {
                    "afterServiceInfo": { "afterServiceTelephoneNumber": "010-1111-2222" },
                    "optionInfo": {
                        "optionCombinationGroupNames": {
                            "optionGroupName1": "색상",
                            "optionGroupName2": "색상",
                            "optionGroupName3": "  "
                        },
                        "optionCombinations": [
                            { "optionName1": "빨강", "sellerManagerCode": "C-1", "price": 0 },
                            { "optionName1": "빨강", "sellerManagerCode": "C-1", "price": 0 },
                            { "optionName1": "", "sellerManagerCode": "C-2", "price": 0 },
                            { "optionName1": "가".repeat(26), "sellerManagerCode": "C-3", "price": 0 },
                            { "optionName1": "추가금초과", "sellerManagerCode": "C-4", "price": 99_000 }
                        ]
                    }
                },
                "deliveryInfo": {}
            }
        });
        let issues = validate_register_payload(&payload);
        let msgs: Vec<String> = issues
            .iter()
            .map(|i| i["message"].as_str().unwrap_or("").to_string())
            .collect();
        let any = |needle: &str| msgs.iter().any(|m| m.contains(needle));
        assert!(any("그룹명이 비어 있습니다"));
        assert!(any("그룹명 중복"));
        assert!(any("같은 옵션값 조합이 중복"));
        assert!(any("옵션값(optionName1)이 비어 있습니다"));
        assert!(any("네이버 옵션값은 최대 25자"));
        assert!(any("조합 SKU(sellerManagerCode) 중복"));
        assert!(any("허용 범위"));
    }
}
