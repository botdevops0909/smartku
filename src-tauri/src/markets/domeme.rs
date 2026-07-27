//! 도매매(도매꾹 supply 채널) OpenAPI 수집 — 위탁 소싱 전용.
//! 판매 마켓이 아니라 소싱처이므로 검색·상세 조회만 제공한다.
//! API: https://domeggook.com/ssl/api/ (getItemList ver 4.1 / getItemView ver 4.5, om=json)

use serde_json::Value;

const BASE: &str = "https://domeggook.com/ssl/api/";

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

async fn api_get(query: &[(&str, &str)]) -> Result<Value, String> {
    let client = http()?;
    let resp = client
        .get(BASE)
        .query(query)
        .send()
        .await
        .map_err(|e| format!("도매매 API 연결 실패: {}", e))?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("도매매 API 응답 파싱 실패: {}", e))?;
    if !status.is_success() {
        return Err(format!("도매매 API 오류({}): {}", status, body));
    }
    // 오류 응답: {"errors":{"code":..,"message":".."}} 또는 domeggook.errors
    for root in [&body, &body["domeggook"]] {
        let err = &root["errors"];
        if err.is_object() {
            return Err(format!(
                "도매매 API 오류: {}",
                err["message"].as_str().unwrap_or(&err.to_string())
            ));
        }
    }
    Ok(body)
}

/// 응답 루트 정규화 — 버전에 따라 {domeggook:{...}} 래퍼가 있을 수 있다
fn root(body: &Value) -> &Value {
    if body["domeggook"].is_object() {
        &body["domeggook"]
    } else {
        body
    }
}

/// 가격 값 정규화 — 정수(고정가) 또는 "1+3800|20+3500"(수량별 차등)에서 첫 구간 단가
pub fn parse_supply_price(v: &Value) -> i64 {
    if let Some(n) = v.as_i64() {
        return n.max(0);
    }
    if let Some(s) = v.as_str() {
        // "1+3800|20+3500" → 3800, 혹은 "3800" → 3800
        let first = s.split('|').next().unwrap_or(s);
        let amount = first.split('+').nth(1).unwrap_or(first);
        return amount
            .trim()
            .replace(',', "")
            .parse::<i64>()
            .unwrap_or(0)
            .max(0);
    }
    0
}

/// 도매매 상품 검색 (market=supply). 반환: 간소화된 목록 [{no,title,price,thumb,url}]
/// kind: kw(키워드) | id(판매자 아이디) | itemNo(상품번호) — 실호출로 검증된 파라미터.
/// min/max_price(원)는 서버 필터 mnp/mxp로 전달된다 (0 = 미사용).
pub async fn search_items(
    api_key: &str,
    kind: &str,
    query: &str,
    page: i64,
    min_price: i64,
    max_price: i64,
) -> Result<Value, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("도매매 API 키가 없습니다 — 설정에서 저장하세요".into());
    }
    let kind = match kind {
        "id" => "id",
        "itemNo" => "itemNo",
        _ => "kw",
    };
    let pg = page.max(1).to_string();
    let mnp = min_price.max(0).to_string();
    let mxp = max_price.max(0).to_string();
    let mut query_params: Vec<(&str, &str)> = vec![
        ("ver", "4.1"),
        ("mode", "getItemList"),
        ("aid", key),
        ("market", "supply"),
        ("om", "json"),
        (kind, query.trim()),
        ("sz", "50"),
        ("pg", &pg),
        ("so", "rd"),
    ];
    if min_price > 0 {
        query_params.push(("mnp", &mnp));
    }
    if max_price > 0 {
        query_params.push(("mxp", &mxp));
    }
    let body = api_get(&query_params).await?;
    let r = root(&body);
    // 목록 경로가 버전에 따라 다를 수 있어 방어적으로 찾는다: itemList.item | list.item | items
    let candidates = [
        &r["itemList"]["item"],
        &r["list"]["item"],
        &r["items"],
        &r["item"],
    ];
    let arr = candidates
        .iter()
        .find(|v| v.is_array())
        .map(|v| v.as_array().cloned().unwrap_or_default())
        .unwrap_or_default();
    let rows: Vec<Value> = arr
        .iter()
        .filter_map(|it| {
            let no = it["no"]
                .as_i64()
                .map(|n| n.to_string())
                .or_else(|| it["no"].as_str().map(String::from))?;
            let title = it["title"].as_str().unwrap_or("(제목 없음)").to_string();
            let price = parse_supply_price(&it["price"]);
            let thumb = ["thumb", "img", "image"]
                .iter()
                .find_map(|k| {
                    let t = &it[*k];
                    t.as_str()
                        .map(String::from)
                        .or_else(|| t["large"].as_str().map(String::from))
                        .or_else(|| t["small"].as_str().map(String::from))
                })
                .unwrap_or_default();
            Some(serde_json::json!({
                "no": no,
                "title": title,
                "price": price,
                "thumb": thumb,
                "url": format!("https://domeggook.com/{}", no),
                "seller": it["id"].as_str().unwrap_or(""),
                "min_qty": it["unitQty"]
                    .as_i64()
                    .or_else(|| it["unitQty"].as_str().and_then(|s| s.parse().ok()))
                    .or_else(|| it["qty"]["moq"].as_i64())
                    .unwrap_or(1),
            }))
        })
        .collect();
    let total = r["header"]["numberOfItems"]
        .as_i64()
        .or_else(|| r["numberOfItems"].as_i64())
        .unwrap_or(rows.len() as i64);
    Ok(serde_json::json!({ "total": total, "items": rows }))
}

/// 도매매 상품 상세 (getItemView ver 4.5)
pub async fn item_view(api_key: &str, no: &str) -> Result<Value, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("도매매 API 키가 없습니다 — 설정에서 저장하세요".into());
    }
    let body = api_get(&[
        ("ver", "4.5"),
        ("mode", "getItemView"),
        ("aid", key),
        ("no", no.trim()),
        ("om", "json"),
    ])
    .await?;
    Ok(root(&body).clone())
}

/// 상세 응답에서 상세페이지 HTML 확보 — desc.contents.item이 URL이면 내려받는다 (최대 300KB)
pub async fn fetch_detail_html(view: &Value) -> String {
    let raw = view["desc"]["contents"]["item"]
        .as_str()
        .or_else(|| view["desc"]["item"].as_str())
        .unwrap_or("");
    if raw.trim().is_empty() {
        return String::new();
    }
    if !raw.trim_start().starts_with("http") {
        return raw.chars().take(300_000).collect();
    }
    let Ok(client) = http() else {
        return String::new();
    };
    match client.get(raw.trim()).send().await {
        Ok(resp) => resp
            .text()
            .await
            .map(|t| t.chars().take(300_000).collect())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// 상세 응답의 주문옵션(selectOpt)에서 값이름→(재고, 추가금)을 방어적으로 추출한다.
/// 스키마 변형에 대비해 name/optName/title 키와 stock/qty/inventory, price/addPrice 키를 두루 본다.
pub fn extract_option_updates(view: &Value) -> Vec<(String, Option<i64>, Option<i64>)> {
    let mut out: Vec<(String, Option<i64>, Option<i64>)> = Vec::new();
    fn walk(v: &Value, out: &mut Vec<(String, Option<i64>, Option<i64>)>, depth: usize) {
        if depth > 6 || out.len() >= 200 {
            return;
        }
        match v {
            Value::Array(arr) => {
                for item in arr.iter().take(200) {
                    walk(item, out, depth + 1);
                }
            }
            Value::Object(map) => {
                let name = ["name", "optName", "title", "value"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(|x| x.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let stock = ["stock", "qty", "inventory", "remain"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(|x| x.as_i64()));
                let price = ["price", "addPrice", "optPrice", "extraPrice"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(|x| x.as_i64()));
                if !name.is_empty() && (stock.is_some() || price.is_some()) {
                    if !out.iter().any(|(n, _, _)| n == &name) {
                        out.push((name, stock, price));
                    }
                } else {
                    for value in map.values().take(50) {
                        walk(value, out, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
    walk(&view["selectOpt"], &mut out, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn option_updates_extracted_defensively() {
        let view = serde_json::json!({
            "selectOpt": { "opts": [
                { "name": "블랙", "stock": 5, "addPrice": 0 },
                { "optName": "화이트", "qty": 0, "price": 1000 },
                { "etc": "무시" }
            ]}
        });
        let got = extract_option_updates(&view);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("블랙".into(), Some(5), Some(0)));
        assert_eq!(got[1], ("화이트".into(), Some(0), Some(1000)));
    }

    #[test]
    fn supply_price_handles_fixed_and_tiered() {
        assert_eq!(parse_supply_price(&serde_json::json!(3800)), 3800);
        assert_eq!(parse_supply_price(&serde_json::json!("3800")), 3800);
        assert_eq!(parse_supply_price(&serde_json::json!("1+3800|20+3500|50+3300")), 3800);
        assert_eq!(parse_supply_price(&serde_json::json!(null)), 0);
        assert_eq!(parse_supply_price(&serde_json::json!(-5)), 0);
    }

    /// UT-P1-020 (SRC-002): 옵션 파싱이 실패해도 잘못된 값을 만들어내지 않는다.
    #[test]
    fn option_extraction_never_invents_values_from_broken_payloads() {
        // 옵션 자체가 없거나 형태가 다르면 빈 목록
        for view in [
            serde_json::json!({}),
            serde_json::json!({ "selectOpt": null }),
            serde_json::json!({ "selectOpt": "블랙,화이트" }),
            serde_json::json!({ "selectOpt": { "opts": [] } }),
            // 이름만 있고 재고·추가금이 없으면 갱신 대상이 아니다
            serde_json::json!({ "selectOpt": { "opts": [{ "name": "블랙" }] } }),
            // 이름이 비어 있으면 무시
            serde_json::json!({ "selectOpt": { "opts": [{ "name": "  ", "stock": 5 }] } }),
        ] {
            assert!(
                extract_option_updates(&view).is_empty(),
                "{view} 에서는 옵션을 만들어내면 안 된다"
            );
        }

        // 문자열 재고처럼 형식이 다른 값은 None으로 남겨 기존 값을 덮지 않게 한다
        let view = serde_json::json!({
            "selectOpt": { "opts": [
                { "name": "블랙", "stock": "다섯개", "price": 1000 },
                { "name": "화이트", "stock": 3 }
            ]}
        });
        let got = extract_option_updates(&view);
        assert_eq!(got[0], ("블랙".into(), None, Some(1000)));
        assert_eq!(got[1], ("화이트".into(), Some(3), None));

        // 같은 이름이 여러 번 나와도 한 번만 반영한다
        let duplicated = serde_json::json!({
            "selectOpt": { "opts": [
                { "name": "블랙", "stock": 5 },
                { "name": "블랙", "stock": 0 }
            ]}
        });
        let got = extract_option_updates(&duplicated);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, Some(5));

        // 깊게 중첩된 응답에서도 옵션을 찾아낸다
        let nested = serde_json::json!({
            "selectOpt": { "group": { "list": { "item": [
                { "title": "L", "inventory": 2, "optPrice": 500 }
            ]}}}
        });
        assert_eq!(
            extract_option_updates(&nested),
            vec![("L".to_string(), Some(2), Some(500))]
        );

        // 폭주 방지 — 200개를 넘게 돌려주지 않는다
        let many: Vec<Value> = (0..500)
            .map(|i| serde_json::json!({ "name": format!("옵션{i}"), "stock": i }))
            .collect();
        let huge = serde_json::json!({ "selectOpt": { "opts": many } });
        assert!(extract_option_updates(&huge).len() <= 200);
    }

    /// UT-P1-020 (SRC-002): API 키가 없으면 네트워크를 쓰지 않고 즉시 안내한다.
    #[tokio::test]
    async fn missing_api_key_is_reported_without_calling_the_api() {
        for key in ["", "   "] {
            let err = search_items(key, "kw", "티셔츠", 1, 0, 0)
                .await
                .expect_err("키 없음");
            assert!(err.contains("API 키가 없습니다"), "{err}");
            let err = item_view(key, "12345").await.expect_err("키 없음");
            assert!(err.contains("API 키가 없습니다"), "{err}");
        }
    }
}
