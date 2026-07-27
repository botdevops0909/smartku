//! 쿠팡 WING OpenAPI (Marketplace)
//! 인증: HMAC-SHA256 서명 (CEA)
//! 문서: https://developers.coupangcorp.com/hc/ko

use super::{
    http, need, Creds, FetchedOrder, FetchedProduct, MarketCategory, NewListing, RegisteredProduct,
};
use chrono::{Duration, FixedOffset, Utc};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

const HOST: &str = "https://api-gateway.coupang.com";

/// Authorization 헤더 생성.
/// message = signed_date + method + path + query (query는 '?' 없이)
fn auth_header(
    method: &str,
    path: &str,
    query: &str,
    access_key: &str,
    secret_key: &str,
) -> Result<String, String> {
    let signed_date = Utc::now().format("%y%m%dT%H%M%SZ").to_string();
    let message = format!("{}{}{}{}", signed_date, method, path, query);
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret_key.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(message.as_bytes());
    let signature = hex::encode(mac.finalize().into_bytes());
    Ok(format!(
        "CEA algorithm=HmacSHA256, access-key={}, signed-date={}, signature={}",
        access_key, signed_date, signature
    ))
}

/// 서명 포함 GET 호출. query 문자열은 서명과 요청 URL에 문자 그대로 동일하게 사용해야 함.
async fn api_get(creds: &Creds, path: &str, query: &str) -> Result<Value, String> {
    let access_key = need(creds, "access_key", "쿠팡 Access Key")?;
    let secret_key = need(creds, "secret_key", "쿠팡 Secret Key")?;
    let auth = auth_header("GET", path, query, access_key, secret_key)?;

    let url = if query.is_empty() {
        format!("{}{}", HOST, path)
    } else {
        format!("{}{}?{}", HOST, path, query)
    };
    let resp = http()?
        .get(url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json;charset=UTF-8")
        .send()
        .await
        .map_err(|e| format!("쿠팡 요청 실패: {}", e))?;

    // M-4: 상태를 먼저 확보하고 본문은 text로 받는다.
    // 502/HTML 게이트웨이 오류에서 json() 강제 파싱이 실패하면 실제 상태코드가 소실되므로,
    // text를 먼저 읽고 JSON은 나중에 파싱해 오류 메시지를 보존한다.
    let http_status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !http_status.is_success() {
        let msg = body["message"]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let t = text.trim();
                if t.is_empty() {
                    http_status.to_string()
                } else {
                    t.chars().take(300).collect()
                }
            });
        return Err(format!("쿠팡 API 오류({}): {}", http_status, msg));
    }
    if body.is_null() && !text.trim().is_empty() {
        return Err(format!(
            "쿠팡 응답 파싱 실패({}): {}",
            http_status,
            text.chars().take(200).collect::<String>()
        ));
    }
    Ok(body)
}

async fn get_ordersheets(creds: &Creds, query: &str) -> Result<Value, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let path = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/ordersheets",
        vendor_id
    );
    api_get(creds, &path, query).await
}

pub async fn test_connection(creds: &Creds) -> Result<String, String> {
    // 일단위 조회 모드(status 필수)로 오늘 하루 조회 — 인증/업체코드 유효성 확인 목적
    let today = Utc::now()
        .with_timezone(&FixedOffset::east_opt(9 * 3600).unwrap())
        .format("%Y-%m-%d")
        .to_string();
    let query = format!(
        "createdAtFrom={}&createdAtTo={}&status=ACCEPT",
        today, today
    );
    get_ordersheets(creds, &query).await?;
    Ok("쿠팡 WING OpenAPI 인증 성공".into())
}

pub async fn fetch_orders(creds: &Creds) -> Result<Vec<FetchedOrder>, String> {
    // 분단위 조회(searchType=timeFrame): 최근 24시간. 쿠팡은 status가 필수 파라미터라
    // 주요 상태를 순회하며 수집한다 (없으면 400 "required parameters are missing").
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let now = Utc::now().with_timezone(&kst);
    // 쿠팡 규정: 조회 범위가 1일 "미만"이어야 함 — 정확히 24시간은 거부되므로 23시간
    let from = (now - Duration::hours(23))
        .format("%Y-%m-%dT%H:%M")
        .to_string();
    let to = now.format("%Y-%m-%dT%H:%M").to_string();

    let mut out = Vec::new();
    const STATUSES: [&str; 6] = [
        "ACCEPT",
        "INSTRUCT",
        "DEPARTURE",
        "DELIVERING",
        "FINAL_DELIVERY",
        "NONE_TRACKING",
    ];
    for st in STATUSES {
        let mut next_token = String::new();

        for _ in 0..20 {
            let mut query = format!(
                "createdAtFrom={}&createdAtTo={}&searchType=timeFrame&status={}&maxPerPage=50",
                from, to, st
            );
            if !next_token.is_empty() {
                query.push_str("&nextToken=");
                query.push_str(&next_token);
            }
            let body = get_ordersheets(creds, &query).await?;

            for sheet in body["data"].as_array().cloned().unwrap_or_default() {
                let order_id = sheet["orderId"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .or_else(|| sheet["orderId"].as_str().map(String::from))
                    .unwrap_or_default();
                let buyer = sheet["orderer"]["name"].as_str().unwrap_or("").to_string();
                let date = sheet["orderedAt"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(10)
                    .collect::<String>();
                let mapped = map_status(sheet["status"].as_str().unwrap_or(""));
                let rcv = &sheet["receiver"];
                let receiver = rcv["name"].as_str().unwrap_or("").to_string();
                let phone = rcv["safeNumber"].as_str().unwrap_or("").to_string();
                let address = format!(
                    "{} {}",
                    rcv["addr1"].as_str().unwrap_or(""),
                    rcv["addr2"].as_str().unwrap_or("")
                )
                .trim()
                .to_string();
                let memo = sheet["parcelPrintMessage"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();

                if let Some(items) = sheet["orderItems"].as_array() {
                    for (idx, item) in items.iter().enumerate() {
                        let qty = item["shippingCount"].as_i64().unwrap_or(1);
                        // orderPrice = 아이템 결제금액(합계). 없으면 단가×수량으로 근사
                        let amount = item["orderPrice"].as_i64().unwrap_or_else(|| {
                            item["salesPrice"].as_i64().unwrap_or(0) * qty.max(1)
                        });
                        let suffix = item["vendorItemId"]
                            .as_i64()
                            .map(|v| v.to_string())
                            .unwrap_or_else(|| idx.to_string());
                        out.push(FetchedOrder {
                            order_no: format!("{}-{}", order_id, suffix),
                            product: item["vendorItemName"]
                                .as_str()
                                .unwrap_or("(상품명 없음)")
                                .to_string(),
                            qty,
                            amount,
                            buyer: buyer.clone(),
                            status: mapped.clone(),
                            date: date.clone(),
                            receiver: receiver.clone(),
                            phone: phone.clone(),
                            address: address.clone(),
                            memo: memo.clone(),
                        });
                    }
                }
            }

            next_token = body["nextToken"].as_str().unwrap_or("").to_string();
            if next_token.is_empty() {
                break;
            }
        }
    }
    Ok(out)
}

/// 서명 포함 PUT 호출 (JSON body).
async fn api_put_json(creds: &Creds, path: &str, body: &Value) -> Result<Value, String> {
    let access_key = need(creds, "access_key", "쿠팡 Access Key")?;
    let secret_key = need(creds, "secret_key", "쿠팡 Secret Key")?;
    let auth = auth_header("PUT", path, "", access_key, secret_key)?;
    let resp = http()?
        .put(format!("{}{}", HOST, path))
        .header("Authorization", auth)
        .header("Content-Type", "application/json;charset=UTF-8")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("쿠팡 요청 실패: {}", e))?;
    let http_status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if !http_status.is_success() {
        return Err(format!(
            "쿠팡 API 오류({}): {}",
            http_status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ));
    }
    Ok(out)
}

/// 일괄 처리 응답 검사: data.responseList[] 중 succeed=false 항목을 실패 메시지로
fn check_batch_response(out: &Value, label: &str) -> Result<(), String> {
    if let Some(list) = out["data"]["responseList"].as_array() {
        let fails: Vec<String> = list
            .iter()
            .filter(|r| !r["succeed"].as_bool().unwrap_or(true))
            .map(|r| {
                r["resultMessage"]
                    .as_str()
                    .or_else(|| r["resultCode"].as_str())
                    .unwrap_or("실패")
                    .to_string()
            })
            .collect();
        if !fails.is_empty() {
            return Err(format!("쿠팡 {} 실패 — {}", label, fails.join(", ")));
        }
    }
    Ok(())
}

/// 로컬 주문번호("{orderId}-{vendorItemId}")를 분해하고 발주서에서 shipmentBoxId를 해석.
/// 반환: (order_id, vendor_item_id, shipment_box_id)
async fn resolve_order_ref(creds: &Creds, order_no: &str) -> Result<(i64, i64, i64), String> {
    let (order_id_s, suffix) = order_no
        .rsplit_once('-')
        .ok_or_else(|| format!("쿠팡 주문번호 형식이 아닙니다: {}", order_no))?;
    let order_id: i64 = order_id_s
        .parse()
        .map_err(|_| format!("쿠팡 주문번호 형식이 아닙니다: {}", order_no))?;
    let want_item: i64 = suffix.parse().unwrap_or(0);

    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let path = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/{}/ordersheets",
        vendor_id, order_id
    );
    let body = api_get(creds, &path, "").await?;
    let sheets = body["data"].as_array().cloned().unwrap_or_default();
    let sheet_ref = |sheet: &Value| -> (i64, i64) {
        let box_id = sheet["shipmentBoxId"].as_i64().unwrap_or(0);
        let first_item = sheet["orderItems"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|it| it["vendorItemId"].as_i64())
            .unwrap_or(0);
        (box_id, first_item)
    };
    // 1) vendorItemId가 일치하는 발주서 우선
    for sheet in &sheets {
        let items = sheet["orderItems"].as_array().cloned().unwrap_or_default();
        if want_item > 0
            && items
                .iter()
                .any(|it| it["vendorItemId"].as_i64().unwrap_or(-1) == want_item)
        {
            let (box_id, _) = sheet_ref(sheet);
            if box_id > 0 {
                return Ok((order_id, want_item, box_id));
            }
        }
    }
    // 2) 접미사가 vendorItemId가 아닌 예전 데이터(want_item==0)에 한해 첫 발주서로 폴백.
    //    #3: want_item>0(명시적 vendorItemId)인데 일치 발주서가 없으면, 엉뚱한 박스에 송장이
    //    붙는 것을 막기 위해 첫 박스로 추측하지 않고 에러를 낸다.
    if want_item == 0 {
        if let Some(sheet) = sheets.first() {
            let (box_id, first_item) = sheet_ref(sheet);
            if box_id > 0 {
                return Ok((order_id, first_item, box_id));
            }
        }
        return Err(format!("쿠팡 주문 {}의 배송박스를 찾지 못했습니다", order_no));
    }
    Err(format!(
        "쿠팡 주문 {}에서 해당 상품(vendorItemId {})의 발주서를 찾지 못했습니다 — \
         잘못된 박스로 송장이 붙는 것을 막기 위해 중단합니다",
        order_no, want_item
    ))
}

/// 상품준비중 처리: 신규주문(ACCEPT) → 배송준비(INSTRUCT)
pub async fn acknowledge_order(creds: &Creds, order_no: &str) -> Result<(), String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let (_order_id, _item, box_id) = resolve_order_ref(creds, order_no).await?;
    let path = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/ordersheets/acknowledgement",
        vendor_id
    );
    let out = api_put_json(
        creds,
        &path,
        &serde_json::json!({ "vendorId": vendor_id, "shipmentBoxIds": [box_id] }),
    )
    .await?;
    check_batch_response(&out, "상품준비중 처리")
}

/// 발송처리(송장 업로드): 배송준비(INSTRUCT) → 배송중(DEPARTURE)
pub async fn dispatch_order(
    creds: &Creds,
    order_no: &str,
    delivery_company: &str,
    tracking_no: &str,
) -> Result<(), String> {
    if delivery_company.trim().is_empty() || tracking_no.trim().is_empty() {
        return Err("발송처리에는 택배사와 송장번호가 필요합니다".into());
    }
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let (order_id, vendor_item_id, box_id) = resolve_order_ref(creds, order_no).await?;
    if vendor_item_id <= 0 {
        return Err(format!(
            "쿠팡 주문 {}의 vendorItemId를 확인하지 못했습니다",
            order_no
        ));
    }
    let path = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/orders/invoices",
        vendor_id
    );
    let out = api_post(
        creds,
        &path,
        &serde_json::json!({
            "vendorId": vendor_id,
            "orderSheetInvoiceApplyDtos": [{
                "shipmentBoxId": box_id,
                "orderId": order_id,
                "vendorItemId": vendor_item_id,
                "deliveryCompanyCode": delivery_company,
                "invoiceNumber": tracking_no,
                "splitShipping": false,
                "preSplitShipped": false,
                "estimatedShippingDate": ""
            }]
        }),
    )
    .await?;
    check_batch_response(&out, "발송처리(송장 업로드)")
}

/// 쿠팡 판매자 주문취소 (품절/오류 사유) — POST v5 orders/{orderId}/cancel.
/// ⚠️ 고객 환불이 발생하는 실거래 동작. vendor_item_ids + receipt_counts를 명시적으로 받아 그 항목만 취소.
/// middle_code: CCTTER(재고오류)|CCPNER(파트너오류)|CCPRER(가격오류). 결제완료/상품준비중 상태에서만 가능.
pub async fn cancel_order(
    creds: &Creds,
    order_id: i64,
    vendor_item_ids: Vec<i64>,
    receipt_counts: Vec<i64>,
    middle_code: &str,
) -> Result<String, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    // 취소 API는 WING 로그인 ID(userId)가 필수 — 계정 자격증명에 user_id로 저장돼 있어야 한다.
    let user_id = creds
        .get("user_id")
        .or_else(|| creds.get("wing_user_id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "쿠팡 주문취소에는 WING 로그인 ID가 필요합니다 — 마켓연동 계정 설정에 user_id(WING 로그인 아이디)를 추가하세요"
                .to_string()
        })?;
    if vendor_item_ids.is_empty() || vendor_item_ids.len() != receipt_counts.len() {
        return Err("취소할 옵션(vendorItemId)과 수량 배열의 길이가 같아야 합니다".into());
    }
    let mid = match middle_code {
        "CCPNER" | "CCPRER" => middle_code,
        _ => "CCTTER",
    };
    let path = format!(
        "/v2/providers/openapi/apis/api/v5/vendors/{}/orders/{}/cancel",
        vendor_id, order_id
    );
    let body = serde_json::json!({
        "orderId": order_id,
        "vendorItemIds": vendor_item_ids,
        "receiptCounts": receipt_counts,
        "bigCancelCode": "CANERR",
        "middleCancelCode": mid,
        "vendorId": vendor_id,
        "userId": user_id
    });
    api_post(creds, &path, &body).await?;
    Ok(format!("쿠팡 주문 {} 취소 처리 완료", order_id))
}

/// 반품요청 승인 — 주문번호로 최근 31일 반품접수(receiptId)를 찾아 approval 처리.
/// 쿠팡 반품 승인 API는 receiptId(접수번호) 기준이라 주문번호에서 한 번 해석해야 한다.
pub async fn approve_return(creds: &Creds, order_no: &str) -> Result<(), String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let now = Utc::now().with_timezone(&kst);
    let base = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/returnRequests",
        vendor_id
    );
    // 최근 31일을 7일씩 끊어 조회 (쿠팡 조회 구간 제한)
    let mut found: Option<(i64, i64)> = None; // (receiptId, cancelCount)
    'outer: for step in 0..5 {
        let to = now - Duration::days(step * 7);
        let from = to - Duration::days(if step == 4 { 3 } else { 7 } - 1);
        let query = format!(
            "searchType=timeFrame&createdAtFrom={}&createdAtTo={}",
            from.format("%Y-%m-%dT00:00"),
            to.format("%Y-%m-%dT23:59")
        );
        let body = api_get(creds, &base, &query).await?;
        for r in body["data"].as_array().unwrap_or(&Vec::new()) {
            let oid = r["orderId"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_default();
            if oid == order_no.trim() {
                let receipt = r["receiptId"].as_i64().unwrap_or(0);
                let count = r["returnItems"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|i| i["purchaseCount"].as_i64())
                    .unwrap_or(1);
                if receipt > 0 {
                    found = Some((receipt, count));
                    break 'outer;
                }
            }
        }
    }
    let (receipt_id, cancel_count) = found.ok_or_else(|| {
        format!(
            "주문 {}의 반품접수를 최근 31일에서 찾지 못했습니다",
            order_no
        )
    })?;
    let out = api_put_json(
        creds,
        &format!("{}/{}/approval", base, receipt_id),
        &serde_json::json!({
            "vendorId": vendor_id,
            "receiptId": receipt_id,
            "cancelCount": cancel_count
        }),
    )
    .await?;
    let code_ok = out["code"].as_i64() == Some(200)
        || out["code"].as_str() == Some("200")
        || out["code"].as_str() == Some("SUCCESS");
    if code_ok || out.is_null() {
        Ok(())
    } else {
        Err(format!(
            "쿠팡 반품승인 실패: {}",
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

const SELLER_PRODUCTS_PATH: &str =
    "/v2/providers/seller_api/apis/api/v1/marketplace/seller-products";
const VENDOR_ITEMS_PATH: &str = "/v2/providers/seller_api/apis/api/v1/marketplace/vendor-items";

fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// 등록상품 목록 조회. 상세 API는 사용자가 검색·필터 후 고른 상품에만 별도로 호출한다.
pub async fn fetch_products(creds: &Creds) -> Result<Vec<FetchedProduct>, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();

    // 1) 목록 — nextToken이 끝날 때까지 전부 (안전핀 200페이지 = 1만 상품)
    let mut listed: Vec<(String, String, String, i64, i64)> = Vec::new(); // (id, name, statusName, price, stock)
    let mut next_token = String::new();
    for _ in 0..200 {
        let mut query = format!("vendorId={}&maxPerPage=50", vendor_id);
        if !next_token.is_empty() {
            query.push_str("&nextToken=");
            query.push_str(&next_token);
        }
        let body = api_get(creds, SELLER_PRODUCTS_PATH, &query).await?;
        for p in body["data"].as_array().cloned().unwrap_or_default() {
            let id = p["sellerProductId"]
                .as_i64()
                .map(|v| v.to_string())
                .unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let name = p["sellerProductName"]
                .as_str()
                .unwrap_or("(상품명 없음)")
                .to_string();
            let status_name = p["statusName"].as_str().unwrap_or("").to_string();
            let price = json_i64(&p["salePrice"])
                .or_else(|| json_i64(&p["originalPrice"]))
                .unwrap_or(0);
            let stock = json_i64(&p["maximumBuyCount"]).unwrap_or(0);
            listed.push((id, name, status_name, price, stock));
        }
        next_token = body["nextToken"].as_str().unwrap_or("").to_string();
        if next_token.is_empty() {
            break;
        }
    }

    Ok(listed
        .into_iter()
        .map(|(id, name, status_name, price, stock)| {
            let status = if status_name.contains("승인") || status_name.contains("판매중") {
                if stock == 0 && price > 0 {
                    "품절".to_string()
                } else if stock > 0 && stock <= 20 {
                    "품절임박".to_string()
                } else {
                    "판매중".to_string()
                }
            } else if status_name.is_empty() {
                "판매중".to_string()
            } else {
                status_name
            };
            FetchedProduct {
                name,
                sku: id.clone(),
                price,
                stock,
                status,
                image_url: String::new(),
                origin_no: id,
                detail_html: String::new(),
                images: Vec::new(),
                options_json: String::new(),
                registration_json: String::new(),
            }
        })
        .collect())
}

/// 쿠팡 이미지 경로 → 공개 URL. 이미지 필드는 도메인 없는 상대경로로 오는 경우가 있다.
fn image_path_full_url(path: &str) -> String {
    let path = path.trim();
    if path.starts_with("http") {
        path.to_string()
    } else if !path.is_empty() {
        format!(
            "https://image1.coupangcdn.com/image/{}",
            path.trim_start_matches('/')
        )
    } else {
        String::new()
    }
}

fn image_full_url(item_img: &Value) -> String {
    let cdn = item_img["cdnPath"].as_str().unwrap_or("");
    let vendor = item_img["vendorPath"].as_str().unwrap_or("");
    let url = image_path_full_url(cdn);
    if url.is_empty() {
        image_path_full_url(vendor)
    } else {
        url
    }
}

/// 상품 상세 보강 — 등록상품 조회로 상세 콘텐츠·이미지·아이템(옵션 조합)을 가져온다.
/// GET /v2/providers/seller_api/apis/api/v1/marketplace/seller-products/{sellerProductId}
pub async fn fetch_product_detail(
    creds: &Creds,
    seller_product_id: &str,
) -> Result<super::ProductDetail, String> {
    let body = api_get(
        creds,
        &format!("{}/{}", SELLER_PRODUCTS_PATH, seller_product_id.trim()),
        "",
    )
    .await?;
    let data = &body["data"];
    if !data.is_object() {
        return Err(format!(
            "쿠팡 상품 상세 응답 형식이 예상과 다릅니다: {}",
            body
        ));
    }
    Ok(parse_product_detail(data))
}

/// 등록상품 상세 응답(data)에서 상세페이지·이미지·옵션 조합을 파싱
fn parse_product_detail(data: &Value) -> super::ProductDetail {
    let mut detail = super::ProductDetail::default();
    if let Some(item) = data["items"].as_array().and_then(|items| items.first()) {
        detail.price = json_i64(&item["salePrice"]).or_else(|| json_i64(&item["originalPrice"]));
        detail.stock = json_i64(&item["maximumBuyCount"]);
    }

    // 이미지·옵션 — 쿠팡은 옵션 조합 1개가 아이템 1개
    let empty = Vec::new();
    let items = data["items"].as_array().unwrap_or(&empty);

    // 상세 콘텐츠는 등록상품 조회 응답의 각 items[].contents 아래에 있다.
    // 옵션별 아이템에 같은 상세가 반복될 수 있으므로 중복은 한 번만 저장한다.
    let mut html_parts: Vec<String> = Vec::new();
    let append_contents = |contents: Option<&Vec<Value>>, parts: &mut Vec<String>| {
        let Some(contents) = contents else { return };
        for content in contents {
            let Some(details) = content["contentDetails"].as_array() else {
                continue;
            };
            for detail in details {
                let Some(value) = detail["content"].as_str() else {
                    continue;
                };
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                let is_image_url = detail["detailType"].as_str() == Some("IMAGE")
                    || (value.starts_with("http")
                        && !value.contains('<')
                        && !value.contains(char::is_whitespace));
                let part = if is_image_url {
                    let url = image_path_full_url(value);
                    format!("<img src=\"{}\" style=\"max-width:100%\" />", url)
                } else {
                    value.to_string()
                };
                if !parts.contains(&part) {
                    parts.push(part);
                }
            }
        }
    };
    for item in items {
        append_contents(item["contents"].as_array(), &mut html_parts);
    }
    // 구형 또는 변형 응답의 data.contents 구조도 호환한다.
    if html_parts.is_empty() {
        append_contents(data["contents"].as_array(), &mut html_parts);
    }
    detail.detail_html = html_parts.join("\n");

    let base_price = items
        .first()
        .and_then(|i| json_i64(&i["salePrice"]))
        .unwrap_or(0);
    let mut combos: Vec<(Vec<String>, String, i64, i64)> = Vec::new();
    let group_titles: Vec<String>;
    let mut varying_titles: Vec<String> = Vec::new();
    if items.len() > 1 {
        let mut values_by_title: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for item in items {
            if let Some(attrs) = item["attributes"].as_array() {
                for attr in attrs {
                    let title = attr["attributeTypeName"].as_str().unwrap_or("").trim();
                    let value = attr["attributeValueName"].as_str().unwrap_or("").trim();
                    if title.is_empty() || value.is_empty() {
                        continue;
                    }
                    let values = values_by_title.entry(title.to_string()).or_default();
                    if !values.iter().any(|v| v == value) {
                        values.push(value.to_string());
                    }
                }
            }
        }
        varying_titles = values_by_title
            .into_iter()
            .filter_map(|(title, values)| if values.len() > 1 { Some(title) } else { None })
            .collect();
        if let Some(attrs) = items.first().and_then(|item| item["attributes"].as_array()) {
            varying_titles.sort_by_key(|title| {
                attrs
                    .iter()
                    .position(|attr| attr["attributeTypeName"].as_str() == Some(title.as_str()))
                    .unwrap_or(usize::MAX)
            });
        }
        varying_titles.truncate(3);
    }
    for item in items {
        if let Some(imgs) = item["images"].as_array() {
            for img in imgs {
                let url = image_full_url(img);
                if url.is_empty() {
                    continue;
                }
                let is_rep = img["imageType"].as_str().unwrap_or("") == "REPRESENTATION";
                if is_rep && detail.image_url.is_empty() {
                    detail.image_url = url;
                } else if !detail.images.contains(&url) {
                    detail.images.push(url);
                }
            }
        }
        if items.len() > 1 {
            let mut values: Vec<String> = Vec::new();
            if let Some(attrs) = item["attributes"].as_array() {
                for title in &varying_titles {
                    if let Some(value) = attrs
                        .iter()
                        .find(|attr| attr["attributeTypeName"].as_str() == Some(title.as_str()))
                        .and_then(|attr| attr["attributeValueName"].as_str())
                        .filter(|value| !value.trim().is_empty())
                    {
                        values.push(value.to_string());
                    }
                }
            }
            if values.is_empty() {
                let name = item["itemName"].as_str().unwrap_or("");
                if !name.is_empty() {
                    values.push(name.to_string());
                }
            }
            if !values.is_empty() {
                combos.push((
                    values,
                    item["externalVendorSku"]
                        .as_str()
                        .or_else(|| item["externalVendorSkuCode"].as_str())
                        .unwrap_or("")
                        .to_string(),
                    json_i64(&item["salePrice"]).unwrap_or(base_price) - base_price,
                    json_i64(&item["maximumBuyCount"]).unwrap_or(0),
                ));
            }
        }
    }
    group_titles = if varying_titles.is_empty() && !combos.is_empty() {
        vec!["옵션".to_string()]
    } else {
        varying_titles
    };
    if !combos.is_empty() {
        detail.options_json = super::options_json_from_combos(&group_titles, &combos);
    }

    // 등록정보 — 카테고리·배송비·브랜드·제조사 (registration 키는 앱 편집화면과 동일)
    let reg = &mut detail.registration;
    if let Some(cat) = data["displayCategoryCode"].as_i64() {
        reg.insert(
            "coupang_category_code".into(),
            serde_json::json!(cat.to_string()),
        );
    }
    if let Some(v) = data["deliveryCharge"].as_i64() {
        reg.insert("delivery_charge".into(), serde_json::json!(v.to_string()));
    }
    if let Some(v) = data["freeShipOverAmount"].as_i64() {
        if v > 0 {
            reg.insert(
                "free_ship_over_amount".into(),
                serde_json::json!(v.to_string()),
            );
        }
    }
    if let Some(v) = data["returnCharge"].as_i64() {
        reg.insert("return_charge".into(), serde_json::json!(v.to_string()));
    }
    if let Some(b) = data["brand"].as_str() {
        if !b.is_empty() {
            reg.insert("brand".into(), serde_json::json!(b));
        }
    }
    if let Some(m) = data["manufacture"].as_str() {
        if !m.is_empty() {
            reg.insert("manufacturer".into(), serde_json::json!(m));
        }
    }
    detail
}

/// 서명 포함 POST 호출 (JSON 바디)
async fn api_post(creds: &Creds, path: &str, body: &Value) -> Result<Value, String> {
    let access_key = need(creds, "access_key", "쿠팡 Access Key")?;
    let secret_key = need(creds, "secret_key", "쿠팡 Secret Key")?;
    let auth = auth_header("POST", path, "", access_key, secret_key)?;

    let resp = http()?
        .post(format!("{}{}", HOST, path))
        .header("Authorization", auth)
        .header("Content-Type", "application/json;charset=UTF-8")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("쿠팡 요청 실패: {}", e))?;
    let http_status = resp.status();
    let out: Value = resp.json().await.map_err(|e| e.to_string())?;
    if !http_status.is_success() {
        return Err(format!(
            "쿠팡 API 오류({}): {}",
            http_status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ));
    }
    Ok(out)
}

/// 출고지 코드 자동 조회 (첫 번째 출고지)
async fn first_outbound_code(creds: &Creds) -> Result<String, String> {
    let body = api_get(
        creds,
        "/v2/providers/marketplace_openapi/apis/api/v1/vendor/shipping-place/outbound",
        "pageNum=1&pageSize=50",
    )
    .await?;
    let list = body["content"]
        .as_array()
        .or_else(|| body["data"]["content"].as_array())
        .or_else(|| body["data"].as_array())
        .cloned()
        .unwrap_or_default();
    list.first()
        .and_then(|p| {
            p["outboundShippingPlaceCode"]
                .as_i64()
                .map(|v| v.to_string())
                .or_else(|| p["outboundShippingPlaceCode"].as_str().map(String::from))
        })
        .ok_or_else(|| "쿠팡 출고지를 찾지 못했습니다. WING에서 출고지를 등록해 주세요.".into())
}

struct ReturnCenter {
    code: String,
    name: String,
    contact: String,
    zip: String,
    addr: String,
    addr_detail: String,
}

/// 반품지 자동 조회 — creds의 return_center_code가 있으면 해당 반품지, 없으면 첫 번째
async fn find_return_center(creds: &Creds) -> Result<ReturnCenter, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let body = api_get(
        creds,
        &format!(
            "/v2/providers/openapi/apis/api/v4/vendors/{}/returnShippingCenters",
            vendor_id
        ),
        "pageNum=1&pageSize=50",
    )
    .await?;
    let list = body["data"]["content"]
        .as_array()
        .or_else(|| body["content"].as_array())
        .cloned()
        .unwrap_or_default();
    if list.is_empty() {
        return Err("쿠팡 반품지를 찾지 못했습니다. WING에서 반품지를 등록해 주세요.".into());
    }
    let wanted = creds
        .get("return_center_code")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let pick = wanted
        .as_ref()
        .and_then(|code| {
            list.iter().find(|c| {
                c["returnCenterCode"].as_str() == Some(code.as_str())
                    || c["returnCenterCode"]
                        .as_i64()
                        .map(|v| v.to_string())
                        .as_deref()
                        == Some(code.as_str())
            })
        })
        .or_else(|| list.first())
        .unwrap();

    let code = pick["returnCenterCode"]
        .as_str()
        .map(String::from)
        .or_else(|| pick["returnCenterCode"].as_i64().map(|v| v.to_string()))
        .unwrap_or_default();
    let addr = &pick["placeAddresses"][0];
    Ok(ReturnCenter {
        code,
        name: pick["shippingPlaceName"]
            .as_str()
            .unwrap_or("반품지")
            .to_string(),
        contact: addr["companyContactNumber"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        zip: addr["returnZipCode"].as_str().unwrap_or("").to_string(),
        addr: addr["returnAddress"].as_str().unwrap_or("").to_string(),
        addr_detail: addr["returnAddressDetail"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    })
}

/// 출고지/반품지 목록 조회 — 상품등록 기본값 채우기용
pub async fn list_places(creds: &Creds) -> Result<Value, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;

    let outbound = api_get(
        creds,
        "/v2/providers/marketplace_openapi/apis/api/v1/vendor/shipping-place/outbound",
        "pageNum=1&pageSize=50",
    )
    .await
    .map(|b| {
        let list = b["content"]
            .as_array()
            .or_else(|| b["data"]["content"].as_array())
            .or_else(|| b["data"].as_array())
            .cloned()
            .unwrap_or_default();
        list.iter()
            .map(|p| {
                serde_json::json!({
                    "code": p["outboundShippingPlaceCode"].as_i64().map(|v| v.to_string())
                        .or_else(|| p["outboundShippingPlaceCode"].as_str().map(String::from))
                        .unwrap_or_default(),
                    "name": p["shippingPlaceName"].as_str().unwrap_or("")
                })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    let return_centers = api_get(
        creds,
        &format!(
            "/v2/providers/openapi/apis/api/v4/vendors/{}/returnShippingCenters",
            vendor_id
        ),
        "pageNum=1&pageSize=50",
    )
    .await
    .map(|b| {
        let list = b["data"]["content"]
            .as_array()
            .or_else(|| b["content"].as_array())
            .cloned()
            .unwrap_or_default();
        list.iter()
            .map(|c| {
                let addr = &c["placeAddresses"][0];
                serde_json::json!({
                    "code": c["returnCenterCode"].as_str().map(String::from)
                        .or_else(|| c["returnCenterCode"].as_i64().map(|v| v.to_string()))
                        .unwrap_or_default(),
                    "name": c["shippingPlaceName"].as_str().unwrap_or(""),
                    "address": format!("{} {}",
                        addr["returnAddress"].as_str().unwrap_or(""),
                        addr["returnAddressDetail"].as_str().unwrap_or("")).trim().to_string()
                })
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    Ok(serde_json::json!({ "outbound": outbound, "return_centers": return_centers }))
}

/* ───────────── 카테고리 자동추천 / 카테고리 메타 ───────────── */

/// HTML 태그 제거 (카테고리 추천 요청의 상품설명용, 최대 200자)
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

/// 카테고리 자동추천: POST categorization/predict
/// display_category_code가 비어 있을 때 상품명/설명/브랜드로 노출카테고리를 추천받는다.
pub async fn predict_category(
    creds: &Creds,
    name: &str,
    detail_html: &str,
    brand: &str,
) -> Result<i64, String> {
    let mut payload = serde_json::json!({ "productName": name });
    let desc = strip_tags(detail_html);
    if !desc.is_empty() {
        payload["productDescription"] = Value::from(desc);
    }
    if !brand.is_empty() && brand != "기타" {
        payload["brand"] = Value::from(brand);
    }
    let body = api_post(
        creds,
        "/v2/providers/openapi/apis/api/v1/categorization/predict",
        &payload,
    )
    .await
    .map_err(|e| format!("쿠팡 카테고리 자동추천 호출 실패: {} (WING > 업체정보에서 카테고리 자동매칭 서비스 동의가 필요할 수 있습니다)", e))?;

    let data = &body["data"];
    let result_type = data["autoCategorizationPredictionResultType"]
        .as_str()
        .unwrap_or("");
    if result_type == "SUCCESS" {
        data["predictedCategoryId"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| data["predictedCategoryId"].as_i64())
            .ok_or_else(|| "쿠팡 카테고리 추천 응답에 카테고리 코드가 없습니다".to_string())
    } else {
        Err(format!(
            "쿠팡 카테고리 자동추천 실패({}): {} — 마켓연동에서 노출 카테고리 코드를 직접 입력해 주세요.",
            if result_type.is_empty() { "응답없음" } else { result_type },
            data["comment"].as_str().unwrap_or("상품명 정보 부족")
        ))
    }
}

/// 카테고리 필수 속성(구매옵션) 스펙
struct AttrSpec {
    name: String,
    data_type: String,         // STRING | NUMBER | DATE
    basic_unit: String,        // 예: "개" ("NONE"이면 단위 없음)
    exposed: bool,             // true = 구매옵션(아이템명 구성에 사용), false = 검색옵션
    group: String,             // "NONE"이 아니면 같은 그룹번호 중 1개만 입력해야 함
    required: bool,            // MANDATORY 여부 — 등록 payload에는 필수 속성만 들어간다
    usable_units: Vec<String>, // NUMBER 속성에 허용되는 단위 목록 (예: ["ml","L"])
}

/// 카테고리 메타 — 상품 생성 payload의 notices/attributes를 이 정보로 구성한다
struct CategoryMeta {
    notices: Vec<Value>,
    attrs: Vec<AttrSpec>,
}

/// 카테고리 메타정보 조회: GET meta/category-related-metas/display-category-codes/{code}
/// 필수 고시정보 상세는 전부 "상세페이지 참조"로 채우고, 필수 속성 스펙을 수집한다.
/// 카테고리의 필수 구매옵션 속성명 목록 — AI 상품화가 옵션명을 쿠팡 규격에 정확히 맞추는 데 쓴다.
pub async fn category_option_attr_names(creds: &Creds, category: i64) -> Result<Vec<String>, String> {
    let meta = fetch_category_meta(creds, category).await?;
    Ok(meta
        .attrs
        .iter()
        .filter(|a| a.required && a.exposed)
        .map(|a| a.name.clone())
        .collect())
}

async fn fetch_category_meta(creds: &Creds, category: i64) -> Result<CategoryMeta, String> {
    let body = api_get(
        creds,
        &format!(
            "/v2/providers/seller_api/apis/api/v1/marketplace/meta/category-related-metas/display-category-codes/{}",
            category
        ),
        "",
    )
    .await?;
    let data = &body["data"];
    let empty = Vec::new();

    // 고시정보: '기타 재화'가 있으면 우선, 없으면 첫 번째 고시 카테고리의 필수 상세 전부
    let cats = data["noticeCategories"].as_array().unwrap_or(&empty);
    let pick = cats
        .iter()
        .find(|c| c["noticeCategoryName"].as_str() == Some("기타 재화"))
        .or_else(|| cats.first());
    let mut notices = Vec::new();
    if let Some(cat) = pick {
        let cat_name = cat["noticeCategoryName"].as_str().unwrap_or("기타 재화");
        for d in cat["noticeCategoryDetailNames"]
            .as_array()
            .unwrap_or(&empty)
        {
            if d["required"].as_str() == Some("MANDATORY") {
                notices.push(serde_json::json!({
                    "noticeCategoryName": cat_name,
                    "noticeCategoryDetailName": d["noticeCategoryDetailName"].as_str().unwrap_or(""),
                    "content": "상세페이지 참조"
                }));
            }
        }
    }

    let mut attrs = Vec::new();
    for a in data["attributes"].as_array().unwrap_or(&empty) {
        attrs.push(AttrSpec {
            name: a["attributeTypeName"].as_str().unwrap_or("").to_string(),
            data_type: a["dataType"].as_str().unwrap_or("STRING").to_string(),
            basic_unit: a["basicUnit"].as_str().unwrap_or("").to_string(),
            exposed: a["exposed"].as_str() == Some("EXPOSED"),
            group: a["groupNumber"].as_str().unwrap_or("NONE").to_string(),
            required: a["required"].as_str() == Some("MANDATORY"),
            usable_units: a["usableUnits"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter_map(|u| u.as_str())
                .filter(|u| !u.is_empty() && *u != "NONE")
                .map(String::from)
                .collect(),
        });
    }
    Ok(CategoryMeta { notices, attrs })
}

/// 전체 노출 카테고리 트리 수집: GET meta/display-categories/{code}
/// 응답은 1뎁스 child만 포함하므로 BFS로 전 계층 순회한다 (수천 회 호출, 수 분 소요).
pub async fn fetch_categories(creds: &Creds) -> Result<Vec<MarketCategory>, String> {
    async fn get_node(creds: &Creds, code: i64) -> Result<Value, String> {
        // 레이트리밋·일시 오류로 서브트리가 통째로 빠지지 않게 3회 재시도 (백오프)
        let mut last_err = String::new();
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(400 * attempt)).await;
            }
            match api_get(
                creds,
                &format!(
                    "/v2/providers/seller_api/apis/api/v1/marketplace/meta/display-categories/{}",
                    code
                ),
                "",
            )
            .await
            {
                Ok(v) => return Ok(v),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }
    /// 응답의 child가 재귀 트리로 오면 전부 걷는다 — 노드별 재호출 없이 완전한 목록 확보
    fn walk(node: &Value, parent_path: &str, out: &mut Vec<MarketCategory>) {
        let empty = vec![];
        let children = node["child"].as_array().unwrap_or(&empty);
        for c in children {
            if c["status"].as_str() == Some("DELETED") {
                continue;
            }
            let (code, name) = match (c["displayItemCategoryCode"].as_i64(), c["name"].as_str()) {
                (Some(code), Some(name)) => (code, name.to_string()),
                _ => continue,
            };
            let full = if parent_path.is_empty() {
                name.clone()
            } else {
                format!("{}>{}", parent_path, name)
            };
            let grand = c["child"].as_array().map_or(0, |a| a.len());
            out.push(MarketCategory {
                code: code.to_string(),
                name,
                full_name: full.clone(),
                leaf: grand == 0,
            });
            walk(c, &full, out);
        }
    }

    // 1차: 루트(0) 응답에 손자까지 실려 오면 그 트리 하나로 전체 구성 (API 1콜)
    let root = get_node(creds, 0).await?;
    let mut out: Vec<MarketCategory> = Vec::new();
    walk(&root["data"], "", &mut out);
    let has_depth = out.iter().any(|c| c.full_name.contains('>'));
    if has_depth {
        return Ok(out);
    }

    // 2차: 응답이 직계 1단계만일 때 — BFS로 전 노드 순회 (에러는 재시도 후에도 실패하면 중단해 누락을 숨기지 않는다)
    let mut result: Vec<MarketCategory> = Vec::new();
    let mut frontier: Vec<(i64, String)> = out
        .into_iter()
        .filter_map(|c| c.code.parse::<i64>().ok().map(|n| (n, c.full_name)))
        .collect();
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for (code, full) in frontier {
            let node = get_node(creds, code).await.map_err(|e| {
                format!(
                    "쿠팡 카테고리 트리 순회 실패(코드 {} — 지금까지 {}개): {}",
                    code,
                    result.len(),
                    e
                )
            })?;
            let mut children: Vec<MarketCategory> = Vec::new();
            walk(&node["data"], &full, &mut children);
            let name = full.rsplit('>').next().unwrap_or(&full).to_string();
            result.push(MarketCategory {
                code: code.to_string(),
                name,
                full_name: full.clone(),
                leaf: children.is_empty(),
            });
            for c in children {
                // walk가 찾은 모든 자손을 큐에 — 트리라서 각 노드는 정확히 한 번 방문·기록된다
                if let Ok(n) = c.code.parse::<i64>() {
                    next.push((n, c.full_name));
                }
            }
        }
        frontier = next;
    }
    Ok(result)
}

/// 메타 조회 실패 시 폴백 (기존 하드코딩 값)
fn fallback_meta() -> CategoryMeta {
    CategoryMeta {
        notices: vec![
            serde_json::json!({ "noticeCategoryName": "기타 재화", "noticeCategoryDetailName": "품명 및 모델명", "content": "상세페이지 참조" }),
            serde_json::json!({ "noticeCategoryName": "기타 재화", "noticeCategoryDetailName": "제조자(수입자)", "content": "상세페이지 참조" }),
        ],
        attrs: vec![AttrSpec {
            name: "수량".into(),
            data_type: "NUMBER".into(),
            basic_unit: "개".into(),
            exposed: true,
            group: "NONE".into(),
            required: true,
            usable_units: vec!["개".into()],
        }],
    }
}

/// 필수 속성 배열 구성.
/// 옵션값이 있으면 옵션그룹명과 이름이 같은 속성(대소문자·공백 무시)에 우선 배치하고,
/// 없으면 첫 구매옵션 속성에 넣는다 (레거시 쿠대 initCoupangOption 방식).
/// 나머지는 NUMBER면 "1"+기본단위, 구매옵션 STRING이면 "본품", 검색옵션이면 "상세페이지 참조".
/// 같은 groupNumber 속성은 첫 번째 것 하나만 입력한다.
fn build_attributes(meta: &CategoryMeta, option_title: &str, option_value: &str) -> Vec<Value> {
    if option_value.trim().is_empty() {
        build_attributes_multi(meta, &[])
    } else {
        build_attributes_multi(
            meta,
            &[(option_title.to_string(), option_value.to_string())],
        )
    }
}

/// 다중 옵션그룹 버전 — pairs는 (그룹명, 조합값) 목록 (그룹 순서 유지).
/// 각 그룹값은 이름이 일치하는 속성에 우선 배치되고, 없으면 남은 구매옵션 속성에 순서대로 배치된다.
fn build_attributes_multi(meta: &CategoryMeta, pairs: &[(String, String)]) -> Vec<Value> {
    let norm = |s: &str| s.trim().to_lowercase();
    // 같은 groupNumber는 첫 속성만 입력 대상 — 먼저 입력할 속성 목록을 확정한다
    let mut used_groups: Vec<&str> = Vec::new();
    let emit: Vec<usize> = meta
        .attrs
        .iter()
        .enumerate()
        .filter(|(_, spec)| {
            if !spec.required {
                return false; // 등록 payload에는 필수 속성만 입력
            }
            if spec.group == "NONE" {
                return true;
            }
            if used_groups.contains(&spec.group.as_str()) {
                return false;
            }
            used_groups.push(spec.group.as_str());
            true
        })
        .map(|(i, _)| i)
        .collect();
    // 그룹값을 받을 속성 배정: 이름 매칭(대소문자·공백 무시) 우선, 없으면 남은 첫 구매옵션(비NUMBER)
    let mut assigned: Vec<(usize, String)> = Vec::new();
    for (title, value) in pairs.iter().filter(|(_, v)| !v.trim().is_empty()) {
        let taken: Vec<usize> = assigned.iter().map(|(i, _)| *i).collect();
        let target = emit
            .iter()
            .copied()
            .filter(|i| !taken.contains(i))
            .find(|&i| norm(&meta.attrs[i].name) == norm(title))
            .or_else(|| {
                emit.iter()
                    .copied()
                    .filter(|i| !taken.contains(i))
                    .find(|&i| meta.attrs[i].exposed && meta.attrs[i].data_type != "NUMBER")
            });
        if let Some(i) = target {
            assigned.push((i, value.trim().to_string()));
        }
    }
    let mut out = Vec::new();
    for i in emit {
        let spec = &meta.attrs[i];
        let unit = if spec.basic_unit.is_empty() || spec.basic_unit == "NONE" {
            ""
        } else {
            spec.basic_unit.as_str()
        };
        let value = if let Some((_, v)) = assigned.iter().find(|(t, _)| *t == i) {
            v.clone()
        } else if spec.data_type == "NUMBER" {
            format!("1{}", unit)
        } else if spec.exposed {
            "본품".to_string()
        } else {
            "상세페이지 참조".to_string()
        };
        out.push(serde_json::json!({
            "attributeTypeName": spec.name,
            "attributeValueName": value
        }));
    }
    if out.is_empty() {
        out.push(serde_json::json!({ "attributeTypeName": "수량", "attributeValueName": "1개" }));
    }
    out
}

/// 구매옵션 1개의 입력 규칙 — 카테고리 메타 API의 attributes 항목 그대로
pub struct OptionRule {
    pub name: String,              // 옵션명 (attributeTypeName)
    pub data_type: String,         // STRING | NUMBER | DATE
    pub basic_unit: String,        // 기본 단위 ("NONE"이면 없음)
    pub usable_units: Vec<String>, // 허용 단위 목록 (NUMBER 속성)
    pub required: bool,            // 필수(MANDATORY) 여부
}

/// 카테고리별 정책 요약 — 필수 구매옵션 명칭 + 필수 고시정보 항목 (UI 표시·옵션그룹 기본 세팅용)
pub struct CategoryPolicy {
    pub option_names: Vec<String>,
    pub notice_names: Vec<String>,
    pub option_rules: Vec<OptionRule>,
}

/// 카테고리 정책 조회. 같은 groupNumber 속성은 첫 번째 것만 반환한다 (등록 시 입력 규칙과 동일).
/// option_rules에는 노출(구매)옵션 전체의 입력 규칙(타입·단위·필수여부)을 필수 우선으로 담는다.
pub async fn category_policy(creds: &Creds, category: i64) -> Result<CategoryPolicy, String> {
    let meta = fetch_category_meta(creds, category).await?;
    let mut used_groups: Vec<String> = Vec::new();
    let mut option_names = Vec::new();
    for a in &meta.attrs {
        if !a.exposed || !a.required {
            continue;
        }
        if a.group != "NONE" {
            if used_groups.contains(&a.group) {
                continue;
            }
            used_groups.push(a.group.clone());
        }
        option_names.push(a.name.clone());
    }
    let mut rules: Vec<&AttrSpec> = meta.attrs.iter().filter(|a| a.exposed).collect();
    rules.sort_by_key(|a| !a.required); // 필수 먼저
    let option_rules = rules
        .into_iter()
        .map(|a| OptionRule {
            name: a.name.clone(),
            data_type: a.data_type.clone(),
            basic_unit: if a.basic_unit == "NONE" {
                String::new()
            } else {
                a.basic_unit.clone()
            },
            usable_units: a.usable_units.clone(),
            required: a.required,
        })
        .collect();
    let notice_names = meta
        .notices
        .iter()
        .filter_map(|n| n["noticeCategoryDetailName"].as_str().map(String::from))
        .collect();
    Ok(CategoryPolicy {
        option_names,
        notice_names,
        option_rules,
    })
}

/// 아이템 배열 구성 — 옵션이 있으면 옵션값마다 아이템 1개(옵션사진 포함), 없으면 단일 아이템.
/// notices/attributes는 카테고리 메타 기반으로 채운다.
fn build_items(
    listing: &NewListing,
    name: &str,
    detail: &str,
    meta: &CategoryMeta,
    outbound_days: i64,
    overseas: bool,
) -> Vec<Value> {
    let base_item = |item_name: String,
                     price: i64,
                     stock: i64,
                     image: &str,
                     sku: String,
                     option_pairs: &[(String, String)]| {
        let mut images = vec![serde_json::json!({
            "imageOrder": 0,
            "imageType": "REPRESENTATION",
            "vendorPath": image
        })];
        images.extend(
            listing
                .additional_images
                .iter()
                .take(9)
                .enumerate()
                .map(|(index, url)| {
                    serde_json::json!({
                        "imageOrder": index + 1,
                        "imageType": "DETAIL",
                        "vendorPath": url
                    })
                }),
        );
        // 할인가가 지정되면 originalPrice=정가, salePrice=할인가 (옵션 추가금은 양쪽에 동일 반영)
        let extra = price - listing.price;
        let sale = if listing.sale_price > 0 && listing.sale_price < listing.price {
            listing.sale_price + extra
        } else {
            price
        };
        serde_json::json!({
            "itemName": item_name.chars().take(150).collect::<String>(),
            "originalPrice": price,
            "salePrice": sale,
            "maximumBuyCount": stock.max(0),
            "maximumBuyForPerson": 0,
            "maximumBuyForPersonPeriod": 1,
            "outboundShippingTimeDay": outbound_days,
            "unitCount": 1,
            "taxType": "TAX",
            "adultOnly": "EVERYONE",
            "parallelImported": "NOT_PARALLEL_IMPORTED",
            "overseasPurchased": if overseas { "OVERSEAS_PURCHASED" } else { "NOT_OVERSEAS_PURCHASED" },
            "pccNeeded": overseas,
            "offerCondition": "NEW",
            "externalVendorSku": sku,
            "emptyBarcode": true,
            "emptyBarcodeReason": "바코드 없는 상품",
            "certifications": [],
            "searchTags": listing.keywords.iter().take(20).collect::<Vec<_>>(),
            "images": images,
            "notices": meta.notices,
            "attributes": build_attributes_multi(meta, option_pairs),
            "contents": [{
                "contentsType": "TEXT",
                "contentDetails": [{ "content": detail, "detailType": "TEXT" }]
            }]
        })
    };

    let combos = listing.option_combinations();
    if combos.is_empty() {
        vec![base_item(
            name.to_string(),
            listing.price,
            listing.stock,
            listing.image_url.trim(),
            listing.sku.clone(),
            &[],
        )]
    } else {
        let titles = listing.option_group_titles();
        combos
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let img = if c.image_url.is_empty() {
                    listing.image_url.trim()
                } else {
                    c.image_url.as_str()
                };
                let pairs: Vec<(String, String)> = titles
                    .iter()
                    .cloned()
                    .zip(c.values.iter().cloned())
                    .collect();
                let combo_sku = if c.sku.trim().is_empty() {
                    format!("{}-{}", listing.sku, i + 1)
                } else {
                    c.sku.trim().to_string()
                };
                base_item(
                    format!("{}, {}", name, c.values.join(" ")),
                    listing.price + c.extra_price,
                    c.stock,
                    img,
                    combo_sku,
                    &pairs,
                )
            })
            .collect()
    }
}

/// creds에서 숫자 설정값 읽기 (없거나 파싱 실패 시 기본값)
fn creds_num(creds: &Creds, key: &str, default: i64) -> i64 {
    creds
        .get(key)
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(default)
}

/// creds에서 Y/N 플래그 읽기 — "Y"/"y"/"true"/"1"이면 true
fn creds_flag(creds: &Creds, key: &str) -> bool {
    creds
        .get(key)
        .map(|s| matches!(s.trim(), "Y" | "y" | "true" | "1"))
        .unwrap_or(false)
}

/// 해외구매대행 구비서류 — 인보이스 영수증 URL(invoice_url)이 설정된 경우에만 첨부
fn required_documents(creds: &Creds, overseas: bool) -> Vec<Value> {
    if !overseas {
        return vec![];
    }
    creds
        .get("invoice_url")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|url| {
            vec![serde_json::json!({
                "templateName": "인보이스영수증(해외구매대행 선택시)",
                "vendorDocumentPath": url
            })]
        })
        .unwrap_or_default()
}

/// 등록 payload 조립 — 조회가 필요한 값(카테고리·메타·출고지·반품지)을 받아 순수하게 구성.
/// register_product와 업로드 전문 미리보기(preview_register_payload)가 함께 사용한다.
/// 쿠팡 노출상품명 자동생성 — 규칙: [브랜드] + [상품명/속성], 홍보문구·금지 특수문자·중복 브랜드 제거, 100자.
fn build_coupang_display_name(brand: &str, name: &str) -> String {
    // 홍보/금지 문구 제거 (쿠팡 노출상품명은 홍보성 표현 금지)
    const BANNED: &[&str] = &[
        "최저가", "최저", "할인", "세일", "특가", "이벤트", "사은품", "무료배송", "당일발송",
        "당일출고", "정품", "공식", "베스트", "인기", "추천", "강추", "1위", "무료", "품절임박",
        "한정", "gift", "sale", "best", "hot",
    ];
    let mut s = name.to_string();
    for b in BANNED {
        // 대소문자 무시 치환
        loop {
            let lower = s.to_lowercase();
            if let Some(pos) = lower.find(&b.to_lowercase()) {
                let end = pos + b.len();
                s.replace_range(pos..end, " ");
            } else {
                break;
            }
        }
    }
    // 허용 문자만 (한글/영문/숫자/공백/일부 기호)
    s = s
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || "-_/().,+%".contains(*c))
        .collect();
    // 브랜드 중복 제거 후 앞에 붙임
    let brand = brand.trim();
    let mut out = if !brand.is_empty()
        && brand != "기타"
        && !s.to_lowercase().contains(&brand.to_lowercase())
    {
        format!("{} {}", brand, s)
    } else {
        s
    };
    // 공백 정리
    out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.trim().is_empty() {
        out = name.to_string();
    }
    out.chars().take(100).collect()
}

fn build_register_payload(
    creds: &Creds,
    listing: &NewListing,
    category: i64,
    meta: &CategoryMeta,
    outbound: &str,
    rc: &ReturnCenter,
    vendor_id: &str,
    vendor_user_id: &str,
) -> Value {
    let name: String = super::clean_name(&listing.name).chars().take(100).collect();
    let brand = if listing.brand.trim().is_empty() {
        creds
            .get("brand")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("기타")
    } else {
        listing.brand.trim()
    }
    .to_string();
    // 노출상품명 — 지정(coupang_display_name) 시 그 값, 없으면 쿠팡 규칙(브랜드+상품명+속성 정제)으로 자동생성.
    let display_name: String = match creds.get("coupang_display_name").map(|s| s.trim()) {
        Some(v) if !v.is_empty() => super::clean_name(v).chars().take(100).collect(),
        _ => build_coupang_display_name(&brand, &name),
    };
    let manufacturer = if listing.manufacturer.trim().is_empty() {
        brand.clone()
    } else {
        listing.manufacturer.trim().to_string()
    };
    let detail = if listing.detail_html.trim().is_empty() {
        format!(
            "<p>{}</p><p>상세 내용은 상품 정보를 참조해 주세요.</p>",
            name
        )
    } else {
        listing.detail_html.clone()
    };
    // 배송 설정
    let delivery_company = creds
        .get("delivery_company_code")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("CJGLS");
    let delivery_charge = creds_num(creds, "delivery_charge", 0).max(0);
    let free_ship_over = creds_num(creds, "free_ship_over_amount", 0).max(0);
    let return_charge = creds_num(creds, "return_charge", 2500).max(0);
    let exchange_charge = creds_num(creds, "exchange_charge", return_charge * 2).max(0);
    // 해외구매대행 모드(레거시 쿠대 로직): AGENT_BUY + 개인통관부호 + 인보이스 구비서류,
    // 출고소요일 기본 15일
    let overseas = creds_flag(creds, "overseas_purchase");
    let outbound_days =
        creds_num(creds, "outbound_days", if overseas { 15 } else { 2 }).clamp(1, 30);
    // 배송비 유형: 금액 설정으로 자동 결정
    let (charge_type, delivery_charge, free_ship_over) = if delivery_charge == 0 {
        ("FREE", 0, 0)
    } else if free_ship_over > 0 {
        ("CONDITIONAL_FREE", delivery_charge, free_ship_over)
    } else {
        ("NOT_FREE", delivery_charge, 0)
    };
    // 반품비 자동 최대 계산(coupang_auto_return_max): 규정을 지키는 허용 최대값을 자동 입력.
    // 상한 = 최저 판매 조합가(반품비가 판매가를 넘으면 반려·비합리), 무료배송이면 초도반품비도
    // 같은 값(returnCharge ≥ 초도 규정의 최대), 유료배송은 고객이 이미 초도를 부담하므로 0.
    // 규정 클램프보다 먼저 계산해야 설정 원값(교환배송비)을 후보로 쓸 수 있다.
    let (return_charge, exchange_charge) = if creds_flag(creds, "coupang_auto_return_max") {
        let base_price = if listing.sale_price > 0 && listing.sale_price < listing.price {
            listing.sale_price
        } else {
            listing.price
        };
        let min_combo_price = listing
            .option_combos
            .iter()
            .map(|c| base_price + c.extra_price)
            .min()
            .unwrap_or(base_price)
            .max(0);
        let max_return = return_charge.max(exchange_charge).min(min_combo_price);
        if charge_type == "FREE" {
            (max_return, max_return)
        } else {
            (max_return, 0)
        }
    } else {
        (return_charge, exchange_charge)
    };
    // 쿠팡 규정: 무료배송이면 반품배송비(returnCharge) ≥ 초도반품비(deliveryChargeOnReturn).
    // 기본값(반품비×2)이 이 규정을 어겨 승인반려되므로 마지막 안전핀으로 반품비 이하로 맞춘다.
    let exchange_charge = if charge_type == "FREE" {
        exchange_charge.min(return_charge)
    } else {
        exchange_charge
    };

    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let today = Utc::now()
        .with_timezone(&kst)
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();

    serde_json::json!({
        "displayCategoryCode": category,
        "sellerProductName": name,
        "vendorId": vendor_id,
        "saleStartedAt": today,
        "saleEndedAt": "2099-01-01T23:59:59",
        "displayProductName": display_name,
        "brand": brand,
        "manufacture": manufacturer,
        "generalProductName": name,
        "productGroup": "",
        "deliveryMethod": if overseas { "AGENT_BUY" } else { "SEQUENCIAL" },
        "deliveryCompanyCode": delivery_company,
        "deliveryChargeType": charge_type,
        "deliveryCharge": delivery_charge,
        "freeShipOverAmount": free_ship_over,
        "deliveryChargeOnReturn": exchange_charge,
        "remoteAreaDeliverable": "N",
        "unionDeliveryType": if creds_flag(creds, "no_union_delivery") { "NOT_UNION_DELIVERY" } else { "UNION_DELIVERY" },
        "returnCenterCode": rc.code,
        "returnChargeName": rc.name,
        "companyContactNumber": rc.contact,
        "returnZipCode": rc.zip,
        "returnAddress": rc.addr,
        "returnAddressDetail": rc.addr_detail,
        "returnCharge": return_charge,
        "returnChargeVendor": "N",
        "afterServiceInformation": "A/S 관련 문의는 판매자에게 연락 바랍니다.",
        "afterServiceContactNumber": rc.contact,
        "outboundShippingPlaceCode": outbound,
        "vendorUserId": vendor_user_id,
        "requested": true,
        "requiredDocuments": required_documents(creds, overseas),
        "items": build_items(listing, &name, &detail, meta, outbound_days, overseas)
    })
}

/// 업로드 전문 미리보기 — 네트워크 조회 없이 로컬 설정값과 자리표시자로 payload를 구성한다.
/// 출고지·반품지·카테고리 메타는 실제 배포 시 자동 조회되어 채워진다.
pub fn preview_register_payload(creds: &Creds, listing: &NewListing) -> Value {
    let ph = "(배포 시 자동 조회)".to_string();
    let vendor_id = creds
        .get("vendor_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(업체코드 미설정 — 마켓연동에서 저장)".into());
    let vendor_user_id = creds
        .get("vendor_user_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(WING ID 미설정 — 마켓연동에서 저장)".into());
    let category: i64 = creds
        .get("display_category_code")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let outbound = creds
        .get("outbound_place_code")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ph.clone());
    let rc = ReturnCenter {
        code: creds
            .get("return_center_code")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| ph.clone()),
        name: ph.clone(),
        contact: ph.clone(),
        zip: String::new(),
        addr: ph.clone(),
        addr_detail: String::new(),
    };
    build_register_payload(
        creds,
        listing,
        category,
        &fallback_meta(),
        &outbound,
        &rc,
        &vendor_id,
        &vendor_user_id,
    )
}

/// 업로드 전문 검증 — 쿠팡 OpenAPI(seller-products) 규격 기준으로 필수값·형식·범위를 점검한다.
/// 반환: {"level": "error|warn|info", "path", "message"} 목록 (비어 있으면 통과)
pub fn validate_register_payload(payload: &Value) -> Vec<Value> {
    let mut issues: Vec<Value> = Vec::new();
    let mut push = |level: &str, path: &str, msg: String| {
        issues.push(serde_json::json!({ "level": level, "path": path, "message": msg }));
    };
    // 카테고리
    let cat = payload["displayCategoryCode"].as_i64().unwrap_or(0);
    if cat <= 0 {
        push(
            "warn",
            "displayCategoryCode",
            "노출 카테고리 미설정 — 배포 시 상품명 기반 자동추천을 사용합니다 (직접 지정 권장)"
                .into(),
        );
    }
    // 상품명 — 1~100자 + 공통 규격(홍보문구·반복단어)
    let name = payload["sellerProductName"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        push(
            "error",
            "sellerProductName",
            "상품명이 비어 있습니다".into(),
        );
    } else if name.chars().count() > 100 {
        push(
            "error",
            "sellerProductName",
            format!("상품명 {}자 — 최대 100자", name.chars().count()),
        );
    }
    for (level, msg) in super::validate_product_name(name) {
        push(&level, "sellerProductName", msg);
    }
    // 노출상품명 — 실제 쿠팡 화면에 노출되는 이름. 2024-04부터 100자 초과 시 등록 반려.
    // 쿠팡 권장 형식은 [브랜드]+[일반상품명] — 브랜드가 있는데 노출상품명에 빠져 있으면 안내.
    let display = payload["displayProductName"].as_str().unwrap_or("");
    if display.trim().is_empty() {
        push("warn", "displayProductName", "노출상품명이 비어 있습니다 — 쿠팡이 브랜드+일반상품명 또는 등록상품명으로 대체 노출합니다".into());
    } else {
        if display.chars().count() > 100 {
            push(
                "error",
                "displayProductName",
                format!(
                    "노출상품명 {}자 — 최대 100자(초과 시 등록 반려)",
                    display.chars().count()
                ),
            );
        }
        for (level, msg) in super::validate_product_name(display) {
            push(&level, "displayProductName", msg);
        }
        let brand_v = payload["brand"].as_str().unwrap_or("");
        if !brand_v.trim().is_empty() && brand_v != "기타" && !display.contains(brand_v) {
            push("info", "displayProductName", format!("쿠팡 권장 형식은 [브랜드]+[일반상품명]입니다 — 노출상품명에 브랜드 \"{}\" 포함을 권장", brand_v));
        }
    }
    // 업체코드 / WING ID
    for (key, label) in [
        ("vendorId", "업체코드(Vendor ID)"),
        ("vendorUserId", "WING 로그인 ID"),
    ] {
        let v = payload[key].as_str().unwrap_or("");
        if v.contains("미설정") || v.is_empty() {
            push(
                "error",
                key,
                format!("{}가 없습니다 — 마켓연동에서 저장하세요", label),
            );
        }
    }
    if payload["vendorId"]
        .as_str()
        .map_or(false, |v| !v.starts_with('A') && !v.contains("미설정"))
    {
        push(
            "warn",
            "vendorId",
            "업체코드는 보통 A로 시작합니다 — 값을 확인하세요".into(),
        );
    }
    // 배송비 정합성
    let charge_type = payload["deliveryChargeType"].as_str().unwrap_or("");
    let charge = payload["deliveryCharge"].as_i64().unwrap_or(0);
    let free_over = payload["freeShipOverAmount"].as_i64().unwrap_or(0);
    match charge_type {
        "FREE" if charge != 0 => push(
            "error",
            "deliveryCharge",
            "무료배송(FREE)인데 배송비가 0이 아닙니다".into(),
        ),
        "NOT_FREE" if charge <= 0 => push(
            "error",
            "deliveryCharge",
            "유료배송(NOT_FREE)인데 배송비가 0입니다".into(),
        ),
        "CONDITIONAL_FREE" if charge <= 0 || free_over <= 0 => push(
            "error",
            "deliveryCharge",
            "조건부 무료인데 배송비 또는 기준금액이 0입니다".into(),
        ),
        _ => {}
    }
    // 출고지/반품지 — 미설정이면 배포 시 자동 조회
    for (key, label) in [
        ("outboundShippingPlaceCode", "출고지"),
        ("returnCenterCode", "반품지"),
    ] {
        if payload[key].as_str().map_or(false, |s| s.starts_with('(')) {
            push(
                "info",
                key,
                format!("{}는 배포 시 계정에서 자동 조회되어 채워집니다", label),
            );
        }
    }
    // 아이템(조합) — 쿠팡은 조합 1개당 아이템 1개
    let empty_items = Vec::new();
    let items = payload["items"].as_array().unwrap_or(&empty_items);
    if items.is_empty() {
        push(
            "error",
            "items",
            "아이템이 없습니다 — 판매가·재고를 확인하세요".into(),
        );
    }
    if items.len() > 200 {
        push(
            "warn",
            "items",
            format!(
                "아이템 {}개 — 지나치게 많으면 등록이 느리거나 거부될 수 있습니다",
                items.len()
            ),
        );
    }
    let mut seen_skus: Vec<String> = Vec::new();
    let mut seen_names: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let path = format!("items[{}]", i);
        let item_name = item["itemName"].as_str().unwrap_or("").to_string();
        if item_name.trim().is_empty() {
            push("error", &path, "itemName이 비어 있습니다".into());
        } else if seen_names.contains(&item_name) {
            push(
                "error",
                &path,
                format!(
                    "아이템명 중복: \"{}\" — 옵션 조합 값이 서로 같습니다",
                    item_name
                ),
            );
        } else {
            seen_names.push(item_name);
        }
        let orig = item["originalPrice"].as_i64().unwrap_or(0);
        let sale = item["salePrice"].as_i64().unwrap_or(0);
        if sale < 10 {
            push(
                "error",
                &path,
                format!("판매가 {}원 — 쿠팡은 10원 이상이어야 합니다", sale),
            );
        }
        if sale > orig {
            push(
                "error",
                &path,
                format!("할인가({}원)가 정가({}원)보다 큽니다", sale, orig),
            );
        }
        if item["maximumBuyCount"].as_i64().unwrap_or(0) < 0 {
            push("error", &path, "재고(maximumBuyCount)가 음수입니다".into());
        }
        let sku = item["externalVendorSku"].as_str().unwrap_or("").to_string();
        if sku.is_empty() {
            push(
                "warn",
                &path,
                "externalVendorSku(판매자 SKU)가 비어 있습니다".into(),
            );
        } else if seen_skus.contains(&sku) {
            push(
                "error",
                &path,
                format!(
                    "아이템 SKU 중복: {} — 조합 표에서 SKU를 다르게 지정하세요",
                    sku
                ),
            );
        } else {
            seen_skus.push(sku);
        }
        // 이미지 — 대표(REPRESENTATION) 1장 필수, 경로가 비어 있으면 안 됨
        let rep_path = item["images"].as_array().and_then(|imgs| {
            imgs.iter()
                .find(|im| im["imageType"].as_str() == Some("REPRESENTATION"))
                .map(|im| {
                    im["vendorPath"]
                        .as_str()
                        .or(im["cdnPath"].as_str())
                        .unwrap_or("")
                        .to_string()
                })
        });
        match rep_path {
            None => push(
                "error",
                &path,
                "대표이미지(REPRESENTATION)가 없습니다 — 썸네일을 추가하세요".into(),
            ),
            Some(p2) if p2.trim().is_empty() => push(
                "error",
                &path,
                "대표이미지 경로가 비어 있습니다 — 썸네일을 추가하세요".into(),
            ),
            Some(p2) if p2.starts_with('(') => push(
                "info",
                &path,
                "대표이미지는 배포 시 공개 URL로 발행되어 채워집니다".into(),
            ),
            _ => {}
        }
        // 고시정보/속성 — 카테고리 메타 기반
        if item["notices"].as_array().map_or(true, |n| n.is_empty()) {
            push(
                "warn",
                &path,
                "상품고시정보(notices)가 비어 있습니다 — 배포 시 카테고리 메타로 자동 구성됩니다"
                    .into(),
            );
        }
    }

    // ── 권장 규칙 (쿠팡 상품 등록 가이드) ──
    if payload["brand"].as_str() == Some("기타") {
        push("guide", "brand", "브랜드가 '기타'입니다 — 실제 브랜드명(자체제작 포함)을 입력하면 검색·노출에 유리합니다".into());
    }
    let no_tags = items
        .iter()
        .all(|it| it["searchTags"].as_array().map_or(true, |a| a.is_empty()));
    if !items.is_empty() && no_tags {
        push(
            "guide",
            "items[].searchTags",
            "검색어(searchTags)가 없습니다 — 최대 20개까지 채우면 쿠팡 검색 노출에 도움이 됩니다"
                .into(),
        );
    }
    if name.chars().count() > 50 {
        push(
            "guide",
            "sellerProductName",
            format!(
                "상품명 {}자 — 쿠팡도 브랜드+제품명+핵심속성 위주의 간결한 상품명을 권장합니다",
                name.chars().count()
            ),
        );
    }
    if let Some(first) = items.first() {
        if first["contents"][0]["contentDetails"][0]["content"]
            .as_str()
            .map_or(false, |s| !s.trim().is_empty() && s.chars().count() < 300)
        {
            push("guide", "items[].contents", "상세 내용이 짧습니다 — 상세 이미지(권장 너비 780px)·설명을 보강하면 전환율에 도움이 됩니다".into());
        }
    }
    issues
}

/// 상품등록: POST seller-products (requested=true 자동 승인요청)
///
/// 계정 등록 기본값(creds):
/// - vendor_user_id(WING 로그인 ID, 필수)
/// - display_category_code(비우면 카테고리 자동추천 API 사용)
/// - outbound_place_code / return_center_code(비우면 자동 조회)
/// - delivery_company_code(기본 CJGLS), brand(기본 "기타")
/// - delivery_charge(기본 0 = 무료배송), free_ship_over_amount(조건부 무료 기준금액)
/// - return_charge(반품배송비, 기본 2500), outbound_days(출고 소요일, 기본 2 / 구매대행 15)
/// - overseas_purchase(Y=해외구매대행: AGENT_BUY + 통관부호 + 인보이스), invoice_url(인보이스 영수증 URL)
/// - no_union_delivery(Y=묶음배송 안 함)
///
/// 카테고리 메타정보를 조회해 해당 카테고리의 필수 고시정보·필수 속성을 맞춰 채운다.
/// 등록 전 필수값 검사 (REG-003) — 어떤 HTTP 요청도 보내기 전에 실패시킨다.
/// 성공하면 (업체코드, WING 로그인 ID)를 돌려준다.
pub fn preflight_register<'a>(
    creds: &'a Creds,
    listing: &NewListing,
) -> Result<(&'a str, &'a str), String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let vendor_user_id = need(
        creds,
        "vendor_user_id",
        "쿠팡 WING 로그인 ID(vendor_user_id)",
    )?;
    if listing.image_url.trim().is_empty() {
        return Err(
            "상품 썸네일(대표이미지 URL)이 없습니다. 상품관리 > 상세에서 설정해 주세요.".into(),
        );
    }
    if listing.price < 10 {
        return Err("쿠팡 판매가는 10원 이상이어야 합니다.".into());
    }
    // 노출 카테고리를 직접 지정했다면 숫자여야 한다 (자동추천 경로는 HTTP 조회로 확보)
    if let Some(code) = creds.get("display_category_code").map(|s| s.trim()) {
        if !code.is_empty() && code.parse::<i64>().is_err() {
            return Err("쿠팡 노출 카테고리 코드는 숫자여야 합니다".into());
        }
    }
    Ok((vendor_id, vendor_user_id))
}

pub async fn register_product(
    creds: &Creds,
    listing: &NewListing,
) -> Result<RegisteredProduct, String> {
    let (vendor_id, vendor_user_id) = preflight_register(creds, listing)?;
    let vendor_id = vendor_id.to_string();

    let name: String = super::clean_name(&listing.name).chars().take(100).collect();
    let brand = if listing.brand.trim().is_empty() {
        creds
            .get("brand")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("기타")
    } else {
        listing.brand.trim()
    }
    .to_string();
    let detail = if listing.detail_html.trim().is_empty() {
        format!(
            "<p>{}</p><p>상세 내용은 상품 정보를 참조해 주세요.</p>",
            name
        )
    } else {
        listing.detail_html.clone()
    };

    // 1) 카테고리 확보: 설정값 우선, 없으면 자동추천
    let category: i64 = match creds.get("display_category_code").map(|s| s.trim()) {
        Some(v) if !v.is_empty() => v
            .parse()
            .map_err(|_| "쿠팡 노출 카테고리 코드는 숫자여야 합니다".to_string())?,
        _ => predict_category(creds, &name, &detail, &brand).await?,
    };

    // 2) 카테고리 메타(필수 고시정보/속성) 조회 — 실패해도 폴백으로 진행
    let meta = fetch_category_meta(creds, category)
        .await
        .unwrap_or_else(|_| fallback_meta());

    // 3) 출고지/반품지 확보 (설정값 우선, 없으면 자동 조회)
    let outbound = match creds.get("outbound_place_code").map(|s| s.trim()) {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => first_outbound_code(creds).await?,
    };
    let rc = find_return_center(creds).await?;

    // 4) 전체 payload 구성
    let payload = build_register_payload(
        creds,
        listing,
        category,
        &meta,
        &outbound,
        &rc,
        &vendor_id,
        vendor_user_id,
    );

    let body = api_post(
        creds,
        "/v2/providers/seller_api/apis/api/v1/marketplace/seller-products",
        &payload,
    )
    .await?;

    if body["code"].as_str() == Some("SUCCESS") {
        let id = body["data"]
            .as_i64()
            .map(|v| v.to_string())
            .or_else(|| body["data"].as_str().map(String::from));
        Ok(RegisteredProduct {
            message: format!(
                "쿠팡 등록 성공, 승인요청됨 (등록상품ID {}, 카테고리 {})",
                id.clone().unwrap_or_else(|| "미반환".into()),
                category
            ),
            market_product_no: id,
        })
    } else {
        Err(format!(
            "쿠팡 상품등록 실패: {}",
            body["message"].as_str().unwrap_or(&body.to_string())
        ))
    }
}

/// 서명 포함 PUT (바디 없음, 값은 path variable)
async fn api_put(creds: &Creds, path: &str, query: &str) -> Result<Value, String> {
    let access_key = need(creds, "access_key", "쿠팡 Access Key")?;
    let secret_key = need(creds, "secret_key", "쿠팡 Secret Key")?;
    let auth = auth_header("PUT", path, query, access_key, secret_key)?;
    let url = if query.is_empty() {
        format!("{}{}", HOST, path)
    } else {
        format!("{}{}?{}", HOST, path, query)
    };
    let resp = http()?
        .put(url)
        .header("Authorization", auth)
        .header("Content-Type", "application/json;charset=UTF-8")
        .header("Content-Length", "0")
        .body(Vec::new())
        .send()
        .await
        .map_err(|e| format!("쿠팡 요청 실패: {}", e))?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "쿠팡 API 오류({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ));
    }
    Ok(out)
}

/// SKU(externalVendorSku 또는 sellerProductId)로 vendorItemId 해석.
/// vendorItemId는 상품 승인 완료 후에만 발급된다.
/// 상품의 **모든** vendorItemId 수집 — 옵션(아이템)이 여러 개인 상품은 전부 조작해야 하므로
/// 첫 아이템만 반환하면 안 된다. "vi-1,2,3" 형태(승인 확인으로 저장된 코드)도 지원.
async fn resolve_vendor_item_ids(creds: &Creds, sku: &str) -> Result<Vec<i64>, String> {
    let mut ids: Vec<i64> = Vec::new();
    // 0) 승인 확인으로 저장해 둔 vendorItemId 직접 전달 ("vi-123" 또는 "vi-123,456")
    if let Some(v) = sku.strip_prefix("vi-") {
        let ids: Vec<i64> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if !ids.is_empty() {
            return Ok(ids);
        }
    }
    // 상품수집 시 저장한 sellerProductId 직접 전달 (판매자 SKU가 "0" 같은 숫자여도 오인하지 않음)
    if let Some(seller_id) = sku.strip_prefix("sp-") {
        let detail = api_get(
            creds,
            &format!("{}/{}", SELLER_PRODUCTS_PATH, seller_id),
            "",
        )
        .await?;
        if let Some(items) = detail["data"]["items"].as_array() {
            for item in items {
                if let Some(id) = item["vendorItemId"].as_i64() {
                    if id > 0 && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        if !ids.is_empty() {
            return Ok(ids);
        }
    }
    // 1) externalVendorSku 역조회 — 모든 seller product의 모든 아이템
    let path = format!(
        "/v2/providers/seller_api/apis/api/v1/marketplace/seller-products/external-vendor-sku-codes/{}",
        sku
    );
    if let Ok(body) = api_get(creds, &path, "").await {
        let empty = Vec::new();
        for sp in body["data"].as_array().unwrap_or(&empty) {
            if let Some(items) = sp["items"].as_array() {
                for item in items {
                    if let Some(id) = item["vendorItemId"].as_i64() {
                        if id > 0 && !ids.contains(&id) {
                            ids.push(id);
                        }
                    }
                }
            }
        }
    }
    // 2) 숫자면 sellerProductId로 간주하고 상세에서 전체 수집
    if ids.is_empty() && sku.chars().all(|c| c.is_ascii_digit()) {
        let detail = api_get(creds, &format!("{}/{}", SELLER_PRODUCTS_PATH, sku), "").await?;
        if let Some(items) = detail["data"]["items"].as_array() {
            for item in items {
                if let Some(id) = item["vendorItemId"].as_i64() {
                    if id > 0 && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
    }
    if ids.is_empty() {
        return Err(format!(
            "쿠팡 vendorItemId를 찾지 못했습니다 (SKU '{}'). 상품이 승인 완료된 뒤에만 재고/판매상태 변경이 가능합니다.",
            sku
        ));
    }
    Ok(ids)
}

/// 모든 아이템에 같은 PUT을 적용하고 결과를 요약한다 (부분 실패도 표면화)
async fn put_all_items(
    creds: &Creds,
    ids: &[i64],
    path_of: impl Fn(i64) -> String,
    action: &str,
) -> Result<String, String> {
    let mut ok = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for id in ids {
        match api_put(creds, &path_of(*id), "").await {
            Ok(body) => match check_ok(&body, action, *id) {
                Ok(_) => ok += 1,
                Err(e) => errors.push(e),
            },
            Err(e) => errors.push(e),
        }
    }
    if ok == 0 {
        return Err(format!(
            "쿠팡 {} 실패 (아이템 {}개 전부): {}",
            action,
            ids.len(),
            errors.first().cloned().unwrap_or_default()
        ));
    }
    if errors.is_empty() {
        Ok(format!("쿠팡 {} — 아이템 {}개 전부 반영", action, ok))
    } else {
        Ok(format!(
            "쿠팡 {} — 아이템 {}/{}개 반영 (실패 {}건: {})",
            action,
            ok,
            ids.len(),
            errors.len(),
            errors.first().cloned().unwrap_or_default()
        ))
    }
}

/// sellerProductId 역조회 — externalVendorSku 우선, 숫자면 그대로 사용
async fn resolve_seller_product_id(creds: &Creds, sku: &str) -> Result<i64, String> {
    let path = format!(
        "/v2/providers/seller_api/apis/api/v1/marketplace/seller-products/external-vendor-sku-codes/{}",
        sku
    );
    if let Ok(body) = api_get(creds, &path, "").await {
        if let Some(id) = body["data"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|sp| sp["sellerProductId"].as_i64())
        {
            return Ok(id);
        }
    }
    if sku.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(id) = sku.parse::<i64>() {
            return Ok(id);
        }
    }
    Err(format!(
        "쿠팡 sellerProductId를 찾지 못했습니다 (SKU '{}')",
        sku
    ))
}

/// 서명 포함 DELETE (바디 없음)
async fn api_delete(creds: &Creds, path: &str) -> Result<Value, String> {
    let access_key = need(creds, "access_key", "쿠팡 Access Key")?;
    let secret_key = need(creds, "secret_key", "쿠팡 Secret Key")?;
    let auth = auth_header("DELETE", path, "", access_key, secret_key)?;
    let resp = http()?
        .delete(format!("{}{}", HOST, path))
        .header("Authorization", auth)
        .header("Content-Type", "application/json;charset=UTF-8")
        .send()
        .await
        .map_err(|e| format!("쿠팡 요청 실패: {}", e))?;
    let status = resp.status();
    let out: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!(
            "쿠팡 삭제 실패({}): {}",
            status,
            out["message"].as_str().unwrap_or(&out.to_string())
        ));
    }
    Ok(out)
}

/// 상품별 고객문의(온라인문의) 조회 — GET onlineInquiries (최근 N일, 페이징)
pub async fn fetch_inquiries(
    creds: &Creds,
    days: i64,
) -> Result<Vec<super::naver::FetchedInquiry>, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let kst = FixedOffset::east_opt(9 * 3600).unwrap();
    let now = Utc::now().with_timezone(&kst);
    // 쿠팡 제한: 조회 구간(양 끝 날짜 포함)이 7일 이하 — days-1일 전 ~ 오늘이 정확히 days일 구간
    let from = (now - Duration::days(days.clamp(1, 7) - 1))
        .format("%Y-%m-%d")
        .to_string();
    let to = now.format("%Y-%m-%d").to_string();
    let mut out = Vec::new();
    for page in 1..=10 {
        let path = format!(
            "/v2/providers/openapi/apis/api/v4/vendors/{}/onlineInquiries",
            vendor_id
        );
        let query = format!(
            "inquiryStartAt={}&inquiryEndAt={}&answeredType=ALL&pageNum={}&pageSize=50",
            from, to, page
        );
        let body = api_get(creds, &path, &query).await?;
        let empty = Vec::new();
        let arr = body["data"]["content"]
            .as_array()
            .or_else(|| body["data"].as_array())
            .unwrap_or(&empty);
        if arr.is_empty() {
            break;
        }
        for c in arr {
            let answered = c["commentDtoList"]
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let answer = c["commentDtoList"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|x| x["content"].as_str())
                .unwrap_or("")
                .to_string();
            out.push(super::naver::FetchedInquiry {
                inquiry_id: c["inquiryId"]
                    .as_i64()
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                kind: "상품문의".into(),
                product_name: c["sellerProductName"]
                    .as_str()
                    .or_else(|| c["productName"].as_str())
                    .unwrap_or("")
                    .to_string(),
                title: String::new(),
                question: c["content"].as_str().unwrap_or("").to_string(),
                asked_at: c["inquiryAt"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(19)
                    .collect(),
                answered,
                answer,
                customer: c["buyerEmail"].as_str().unwrap_or("").to_string(),
            });
        }
        if arr.len() < 50 {
            break;
        }
    }
    Ok(out)
}

/// 상품별 고객문의 답변 등록 — POST onlineInquiries/{inquiryId}/replies
pub async fn reply_inquiry(
    creds: &Creds,
    inquiry_id: &str,
    content: &str,
) -> Result<String, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?;
    let vendor_user_id = need(
        creds,
        "vendor_user_id",
        "쿠팡 WING 로그인 ID(vendor_user_id)",
    )?;
    let path = format!(
        "/v2/providers/openapi/apis/api/v4/vendors/{}/onlineInquiries/{}/replies",
        vendor_id,
        inquiry_id.trim()
    );
    let body = api_post(
        creds,
        &path,
        &serde_json::json!({ "content": content, "vendorId": vendor_id, "replyBy": vendor_user_id }),
    )
    .await?;
    let code_ok = body["code"].as_str() == Some("SUCCESS")
        || body["code"].as_i64() == Some(200)
        || body.is_null();
    if code_ok {
        Ok("쿠팡 답변 등록 완료".into())
    } else {
        Err(format!(
            "쿠팡 답변 등록 실패: {}",
            body["message"].as_str().unwrap_or(&body.to_string())
        ))
    }
}

/// 로켓 상품 상태 표시 문자열 — UI 배지·삭제 가드가 이 값(부분일치 "로켓")을 인식한다.
pub const ROCKET_STATUS: &str = "🚀 로켓상품";

/// 셀러 앱에서 조작 불가한 사유 안내 — 삭제/판매중지/가격·재고 변경 시도 시 공통 메시지.
pub const ROCKET_BLOCK_MSG: &str =
    "🚀 로켓그로스(제트배송) 상품입니다. 쿠팡이 배송·재고를 직접 관리하므로 셀러 앱에서는 삭제·판매중지·가격/재고 변경을 할 수 없습니다. 쿠팡 WING에서 처리하세요.";

/// 로켓그로스(제트배송) 상품 여부.
/// 판별: 상세 응답 top-level `rocketGrowthAdditionalInformation` 또는
/// items[].`rocketGrowthItemData` 존재, 혹은 registrationType이 ROCKET 계열.
/// (일반/판매자배송 상품에는 이 필드들이 없다 — 라이브 응답으로 확인.)
pub fn is_rocket_growth(data: &Value) -> bool {
    if data
        .get("rocketGrowthAdditionalInformation")
        .map(|v| !v.is_null())
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(rt) = data.get("registrationType").and_then(|v| v.as_str()) {
        if rt.to_uppercase().contains("ROCKET") {
            return true;
        }
    }
    data["items"]
        .as_array()
        .map(|items| {
            items.iter().any(|it| {
                it.get("rocketGrowthItemData")
                    .map(|v| !v.is_null())
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 등록상품 상태 + 아이템 코드 조회 — (상태명, "vendorItemId들 콤마 조인").
/// vendorItemId는 승인 완료 후에 발급되며, 재고/가격/판매상태 조작에 필요하다.
/// 아이템이 여러 개면 전부 수집한다 (조작은 전체 아이템 대상).
/// "vi-…"로 저장된 조작 코드가 넘어오면 vendor-item 단건 조회로 실제 판매상태를 본다.
pub async fn product_status(
    creds: &Creds,
    seller_product_id: &str,
) -> Result<(String, Option<String>), String> {
    // 조작 코드(vi-123 또는 vi-123,456) 직접 확인 — 승인 완료된 상품의 실시간 판매상태
    if let Some(v) = seller_product_id.trim().strip_prefix("vi-") {
        let ids: Vec<i64> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if ids.is_empty() {
            return Err(
                "저장된 쿠팡 조작 코드가 비어 있습니다 — 상품번호로 상태를 확인하세요".into(),
            );
        }
        let mut sales: Vec<String> = Vec::new();
        for id in &ids {
            let body = api_get(creds, &format!("{}/{}", VENDOR_ITEMS_PATH, id), "").await?;
            let d = &body["data"];
            if d.is_null() {
                return Err(format!(
                    "쿠팡 vendorItemId {} 조회 실패: {}",
                    id,
                    body["message"].as_str().unwrap_or("응답 없음")
                ));
            }
            sales.push(item_sales_status(d).to_string());
        }
        let mut distinct: Vec<&str> = Vec::new();
        for s in &sales {
            if !distinct.contains(&s.as_str()) {
                distinct.push(s);
            }
        }
        let status = if distinct.len() == 1 {
            distinct[0].to_string()
        } else {
            format!("혼합({})", distinct.join(", "))
        };
        return Ok((
            status,
            Some(
                ids.iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        ));
    }

    let detail = api_get(
        creds,
        &format!("{}/{}", SELLER_PRODUCTS_PATH, seller_product_id.trim()),
        "",
    )
    .await?;
    let d = &detail["data"];
    if d.is_null() {
        return Err(format!(
            "쿠팡 상품 조회 실패 ({}): {}",
            seller_product_id.trim(),
            detail["message"]
                .as_str()
                .unwrap_or("응답에 data가 없습니다")
        ));
    }
    // 로켓그로스(제트배송) 상품은 셀러 API로 판매상태·삭제 조작이 불가하다.
    // 상태 자체를 로켓으로 표시해 UI 배지·삭제 가드로 이어진다 (조작코드 None).
    if is_rocket_growth(d) {
        return Ok((ROCKET_STATUS.to_string(), None));
    }
    let items: &[Value] = d["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let ids: Vec<String> = items
        .iter()
        .filter_map(|it| it["vendorItemId"].as_i64())
        .filter(|v| *v > 0)
        .map(|v| v.to_string())
        .collect();
    let code = if ids.is_empty() {
        None
    } else {
        Some(ids.join(","))
    };
    // 아이템별 saleStatus가 상태명보다 정확하다 — 승인완료(statusName)여도 개별 아이템은 중지일 수 있다.
    // 단, saleStatus가 실제로 채워진 아이템만 대상으로 한다 (승인 전엔 키 자체가 없다).
    let mut sales: Vec<&str> = Vec::new();
    for it in items {
        if it["saleStatus"]
            .as_str()
            .map(|s| s.is_empty())
            .unwrap_or(true)
        {
            continue;
        }
        let st = item_sales_status(it);
        if !sales.contains(&st) {
            sales.push(st);
        }
    }
    let status_name = d["statusName"].as_str().unwrap_or("");
    let status_en = d["status"].as_str().unwrap_or("");
    let status = if sales.len() == 1 {
        sales[0].to_string()
    } else if sales.len() > 1 {
        format!("혼합({})", sales.join(", "))
    } else {
        // 아이템 미발급 = 승인 흐름 진행 중 — statusName 우선, 없으면 영문 status 코드.
        // 승인 단계가 여러 갈래라 반려·보류는 상태변경이력의 사유(comment)를 함께 붙여 사용자에게 알린다.
        let flow = seller_flow_status(status_name, status_en);
        if matches!(flow, "승인반려" | "승인보류" | "부분승인완료") {
            match product_status_history(creds, seller_product_id.trim(), 3).await {
                Ok(hist) => {
                    let reason = hist
                        .iter()
                        .map(|(_, c, _, _)| c.trim())
                        .find(|c| !c.is_empty());
                    match reason {
                        Some(r) => return Ok((format!("{} — {}", flow, r), code)),
                        None => return Ok((flow.to_string(), code)),
                    }
                }
                Err(_) => return Ok((flow.to_string(), code)),
            }
        }
        flow.to_string()
    };
    Ok((status, code))
}

/// 노출상품ID(productId) 조회 — 실제 쿠팡 상품 페이지(coupang.com/vp/products/{id}) 링크에 쓴다.
/// seller-products 상세의 data.productId가 노출상품ID. 숫자형이 아니거나 조회 실패 시 빈 문자열.
pub async fn displayed_product_id(
    creds: &Creds,
    seller_product_id: &str,
) -> Result<String, String> {
    let raw = seller_product_id.trim().trim_start_matches("sp-").trim();
    if raw.is_empty() || raw.starts_with("vi-") {
        return Ok(String::new());
    }
    // sellerProductId 확보 — 숫자면 그대로, externalVendorSku면 코드→ID로 resolve
    let sp: i64 = if raw.chars().all(|c| c.is_ascii_digit()) {
        raw.parse().unwrap_or(0)
    } else {
        resolve_seller_product_id(creds, raw).await.unwrap_or(0)
    };
    if sp == 0 {
        return Ok(String::new());
    }
    let detail = api_get(creds, &format!("{}/{}", SELLER_PRODUCTS_PATH, sp), "").await?;
    let d = &detail["data"];
    let id = d["productId"]
        .as_i64()
        .map(|v| v.to_string())
        .or_else(|| {
            d["productId"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_default();
    Ok(id)
}

/// 아이템의 saleStatus(ONSALE/SUSPENDED 등)를 화면용 상태명으로 변환한다
fn item_sales_status(item: &Value) -> &'static str {
    match item["saleStatus"].as_str().unwrap_or("") {
        "ONSALE" | "ON_SALE" => "판매중",
        "SUSPENDED" | "SALES_STOPPED" => "판매중지",
        "OUTOFSTOCK" | "OUT_OF_STOCK" => "품절",
        "DELETED" => "삭제됨",
        other => {
            eprintln!("[coupang] 미지의 아이템 saleStatus: {}", other);
            "(상태 미상)"
        }
    }
}

/// 등록상품 statusName(승인 흐름 상태)을 화면용 상태명으로 변환한다.
/// 쿠팡 WING 공식 승인 단계(상태변경이력 API 기준): 임시저장 → 승인요청 → 심사중 → 승인대기중
/// → 승인완료 | 부분승인완료 | 승인반려 | 상품삭제. statusName은 한글 그대로 온다.
fn map_seller_product_status(name: &str) -> &'static str {
    match name {
        "승인완료" => "승인완료",
        "부분승인완료" => "부분승인완료",
        "승인요청" | "승인대기" | "승인대기중" | "심사중" => "승인대기",
        "반려" | "승인반려" => "승인반려",
        "승인보류" => "승인보류",
        "임시저장" => "임시저장",
        "삭제" | "삭제완료" | "상품삭제" => "삭제됨",
        "" | "(상태 미확인)" => "(상태 미확인)",
        _ => "(상태 미상)",
    }
}

/// 영문 status 코드 매핑 — 상세 조회 응답의 status 필드(IN_REVIEW/APPROVING/APPROVED/…) 기준
fn map_seller_product_status_en(code: &str) -> &'static str {
    match code {
        "APPROVED" => "승인완료",
        "PARTIAL_APPROVED" => "부분승인완료",
        "IN_REVIEW" | "APPROVING" => "승인대기",
        "DENIED" => "승인반려",
        "SAVED" => "임시저장",
        "DELETED" => "삭제됨",
        _ => "(상태 미상)",
    }
}

/// statusName(한글) 우선, 빠졌거나 미상이면 영문 status 코드로 폴하는 승인 흐름 상태 결정
fn seller_flow_status(status_name: &str, status_en: &str) -> &'static str {
    let mapped = map_seller_product_status(status_name);
    if mapped == "(상태 미상)" || mapped == "(상태 미확인)" {
        map_seller_product_status_en(status_en)
    } else {
        mapped
    }
}

/// 쿠팡 실제 재고 스냅샷 — 모든 vendorItemId의 수량/가격/판매상태를 조회한다.
/// 대표 stock은 품절 위험 기준인 아이템 재고 최솟값이며, items에 옵션별 원문 값을 보존한다.
pub async fn inventory_snapshot(creds: &Creds, sku: &str) -> Result<Value, String> {
    let ids = resolve_vendor_item_ids(creds, sku).await?;
    let mut items = Vec::new();
    let mut stocks = Vec::new();
    let mut prices = Vec::new();
    for id in ids {
        let body = api_get(
            creds,
            &format!("{}/{}/inventories", VENDOR_ITEMS_PATH, id),
            "",
        )
        .await?;
        let data = &body["data"];
        let stock = data["amountInStock"].as_i64().unwrap_or(0);
        let price = data["salePrice"].as_i64().unwrap_or(0);
        stocks.push(stock);
        if price > 0 {
            prices.push(price);
        }
        items.push(serde_json::json!({
            "vendor_item_id": id,
            "stock": stock,
            "price": price,
            "on_sale": data["onSale"].as_bool(),
        }));
    }
    Ok(serde_json::json!({
        "stock": stocks.into_iter().min().unwrap_or(0),
        "price": prices.into_iter().min().unwrap_or(0),
        "items": items
    }))
}

/// 상품 상태변경이력 조회 — 최근 이력부터 (최대 max건). (상태, 사유/내용, 처리자, 일시) 목록.
/// 승인 단계가 여러 갈래라 현재 상태만으로는 부족하다 — 반려 사유·심사 진행 경과를 확인할 때 쓴다.
pub async fn product_status_history(
    creds: &Creds,
    seller_product_id: &str,
    max: usize,
) -> Result<Vec<(String, String, String, String)>, String> {
    let path = format!(
        "{}/{}/histories",
        SELLER_PRODUCTS_PATH,
        seller_product_id.trim()
    );
    let body = api_get(creds, &path, "maxPerPage=20").await?;
    let empty = Vec::new();
    let arr = body["data"].as_array().unwrap_or(&empty);
    let mut out = Vec::new();
    for h in arr.iter().take(max) {
        out.push((
            h["status"].as_str().unwrap_or("").to_string(),
            h["comment"].as_str().unwrap_or("").to_string(),
            h["createdBy"].as_str().unwrap_or("").to_string(),
            h["createdAt"].as_str().unwrap_or("").to_string(),
        ));
    }
    Ok(out)
}

/// 상세 응답의 상태 관련 필드를 사람이 읽기 좋게 뽑아 준다 (live 진단용)
pub async fn debug_seller_product_status_fields(
    creds: &Creds,
    seller_product_id: &str,
) -> Result<String, String> {
    let detail = api_get(
        creds,
        &format!("{}/{}", SELLER_PRODUCTS_PATH, seller_product_id.trim()),
        "",
    )
    .await?;
    let d = &detail["data"];
    let mut lines = vec![
        format!("statusName: {}", d["statusName"]),
        format!("status: {}", d["status"]),
    ];
    if let Some(items) = d["items"].as_array() {
        for (i, it) in items.iter().enumerate() {
            lines.push(format!(
                "item[{}] vendorItemId={} saleStatus={} statusName={} status={}",
                i, it["vendorItemId"], it["saleStatus"], it["statusName"], it["status"]
            ));
            if let Some(obj) = it.as_object() {
                let status_keys: Vec<&str> = obj
                    .keys()
                    .filter(|k| k.to_lowercase().contains("status"))
                    .map(|k| k.as_str())
                    .collect();
                lines.push(format!("item[{}] status 계열 키: {:?}", i, status_keys));
            }
        }
    }
    Ok(lines.join("\n"))
}

/// 등록상품의 옵션(아이템) 연결고리 — (externalVendorSku, vendorItemId, 아이템명, 판매가, 재고).
/// vendorItemId는 승인 완료 후에만 발급되므로 미발급 아이템은 건너뛴다.
pub async fn option_links(
    creds: &Creds,
    sku: &str,
) -> Result<Vec<(String, String, String, i64, i64)>, String> {
    let id = resolve_seller_product_id(creds, sku).await?;
    let body = api_get(creds, &format!("{}/{}", SELLER_PRODUCTS_PATH, id), "").await?;
    let mut out = Vec::new();
    if let Some(items) = body["data"]["items"].as_array() {
        for it in items {
            let vid = it["vendorItemId"].as_i64().map(|v| v.to_string()).unwrap_or_default();
            if vid.is_empty() {
                continue;
            }
            let combo_sku = it["externalVendorSku"]
                .as_str()
                .or_else(|| it["externalVendorSkuCode"].as_str())
                .unwrap_or("")
                .to_string();
            let name = it["itemName"].as_str().unwrap_or("").to_string();
            let price = json_i64(&it["salePrice"]).unwrap_or(-1);
            let stock = json_i64(&it["maximumBuyCount"]).unwrap_or(-1);
            out.push((combo_sku, vid, name, price, stock));
        }
    }
    Ok(out)
}

/// 기존 등록상품 전체 수정(PUT) — 등록과 같은 전문에 sellerProductId를 넣어 상세·옵션까지 반영한다.
/// 쿠팡 규정상 수정도 승인 절차를 다시 거친다 (가격·재고만은 vendor-items 조작이 빠르고 승인 불필요).
pub async fn update_listing(creds: &Creds, sku: &str, listing: &NewListing) -> Result<String, String> {
    let seller_product_id = resolve_seller_product_id(creds, sku).await?;
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let vendor_user_id = need(
        creds,
        "vendor_user_id",
        "쿠팡 WING 로그인 ID(vendor_user_id)",
    )?;
    if listing.image_url.trim().is_empty() {
        return Err(
            "상품 썸네일(대표이미지 URL)이 없습니다. 상품관리 > 상세에서 설정해 주세요.".into(),
        );
    }
    if listing.price < 10 {
        return Err("쿠팡 판매가는 10원 이상이어야 합니다.".into());
    }
    let name: String = super::clean_name(&listing.name).chars().take(100).collect();
    let brand = if listing.brand.trim().is_empty() {
        creds
            .get("brand")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("기타")
    } else {
        listing.brand.trim()
    }
    .to_string();
    let detail = if listing.detail_html.trim().is_empty() {
        format!(
            "<p>{}</p><p>상세 내용은 상품 정보를 참조해 주세요.</p>",
            name
        )
    } else {
        listing.detail_html.clone()
    };
    // 카테고리·메타·출고지·반품지 확보 — 등록과 동일한 규칙
    let category: i64 = match creds.get("display_category_code").map(|s| s.trim()) {
        Some(v) if !v.is_empty() => v
            .parse()
            .map_err(|_| "쿠팡 노출 카테고리 코드는 숫자여야 합니다".to_string())?,
        _ => predict_category(creds, &name, &detail, &brand).await?,
    };
    let meta = fetch_category_meta(creds, category)
        .await
        .unwrap_or_else(|_| fallback_meta());
    let outbound = match creds.get("outbound_place_code").map(|s| s.trim()) {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => first_outbound_code(creds).await?,
    };
    let rc = find_return_center(creds).await?;
    let mut payload = build_register_payload(
        creds,
        listing,
        category,
        &meta,
        &outbound,
        &rc,
        &vendor_id,
        vendor_user_id,
    );
    payload["sellerProductId"] = serde_json::json!(seller_product_id);
    let body = api_put_json(creds, SELLER_PRODUCTS_PATH, &payload).await?;
    if body["code"].as_str() == Some("SUCCESS") {
        Ok(format!(
            "쿠팡 수정 요청 성공 — 승인 후 반영됩니다 (등록상품ID {}, 카테고리 {})",
            seller_product_id, category
        ))
    } else {
        Err(format!(
            "쿠팡 수정 실패: {}",
            body["message"].as_str().unwrap_or(&body.to_string())
        ))
    }
}

/// 상품 삭제 — 쿠팡 규정상 **모든 아이템** 판매중지 후 seller-products DELETE.
pub async fn delete_product(creds: &Creds, sku: &str) -> Result<String, String> {
    // 승인 전(vendorItemId 미발급) 상품은 중지 없이 바로 삭제 가능하므로 중지 실패는 기록만 한다
    let stop_note = match set_selling(creds, sku, false).await {
        Ok(_) => String::new(),
        Err(e) => format!(" (판매중지 생략: {})", e),
    };
    let id = resolve_seller_product_id(creds, sku).await?;
    let body = api_delete(creds, &format!("{}/{}", SELLER_PRODUCTS_PATH, id))
        .await
        .map_err(|e| format!("{}{}", e, stop_note))?;
    check_ok(&body, "상품 삭제", id).map(|m| format!("{}{}", m, stop_note))
}

fn check_ok(body: &Value, action: &str, id: i64) -> Result<String, String> {
    let code_ok = body["code"].as_str() == Some("SUCCESS")
        || body["code"].as_i64() == Some(200)
        || body.is_null();
    if code_ok {
        Ok(format!("쿠팡 {} 완료 (vendorItemId {})", action, id))
    } else {
        Err(format!(
            "쿠팡 {} 실패: {}",
            action,
            body["message"].as_str().unwrap_or(&body.to_string())
        ))
    }
}

/// 재고수량 변경: PUT vendor-items/{id}/quantities/{qty}
pub async fn push_stock(creds: &Creds, sku: &str, stock: i64) -> Result<String, String> {
    let ids = resolve_vendor_item_ids(creds, sku).await?;
    let q = stock.max(0);
    put_all_items(
        creds,
        &ids,
        |id| format!("{}/{}/quantities/{}", VENDOR_ITEMS_PATH, id, q),
        &format!("재고 {}개 반영", q),
    )
    .await
}

/// 판매가와 할인가를 함께 변경한다. sellerProduct 전체 수정은 승인 재검토가 발생할 수 있다.
pub async fn push_prices(
    creds: &Creds,
    seller_product_id: &str,
    price: i64,
    sale_price: i64,
) -> Result<String, String> {
    if price < 10 {
        return Err("쿠팡 판매가는 10원 이상이어야 합니다".into());
    }
    if sale_price != 0 && (sale_price < 10 || sale_price >= price) {
        return Err("쿠팡 할인가는 0원이거나 판매가보다 작은 10원 이상이어야 합니다".into());
    }
    let seller_id = seller_product_id.trim().trim_start_matches("sp-");
    if seller_id.is_empty() || !seller_id.chars().all(|c| c.is_ascii_digit()) {
        return Err("쿠팡 sellerProductId를 확인할 수 없습니다".into());
    }
    let path = format!("{}/{}", SELLER_PRODUCTS_PATH, seller_id);
    let body = api_get(creds, &path, "").await?;
    let mut data = body["data"].clone();
    let items = data["items"]
        .as_array_mut()
        .ok_or_else(|| "쿠팡 상품 상세에 items가 없습니다".to_string())?;
    let target_sale = if sale_price > 0 { sale_price } else { price };
    for item in items {
        let current_original = json_i64(&item["originalPrice"])
            .or_else(|| json_i64(&item["salePrice"]))
            .unwrap_or(price);
        let extra = (current_original - price).max(0);
        item["originalPrice"] = serde_json::json!(price + extra);
        item["salePrice"] = serde_json::json!(target_sale + extra);
    }
    data["sellerProductId"] = serde_json::json!(seller_id
        .parse::<i64>()
        .map_err(|_| "쿠팡 sellerProductId 형식 오류")?);
    let out = api_put_json(creds, &path, &data).await?;
    let code_ok = out["code"].as_str() == Some("SUCCESS")
        || out["code"].as_i64() == Some(200)
        || out["data"].is_object()
        || out.is_null();
    if code_ok {
        Ok(format!(
            "쿠팡 판매가 {}원 · 할인가 {} 수정 요청 완료 (승인 후 반영될 수 있음)",
            price,
            if sale_price > 0 {
                format!("{}원", sale_price)
            } else {
                "없음".into()
            }
        ))
    } else {
        Err(format!(
            "쿠팡 가격 수정 실패: {}",
            out["message"].as_str().unwrap_or(&out.to_string())
        ))
    }
}

/// 판매가 변경: PUT vendor-items/{id}/prices/{price} — 모든 아이템에 적용.
/// 주의: 옵션별 추가금이 있는 상품은 모든 아이템이 같은 가격이 되므로,
/// 조합별 가격 유지가 필요하면 재업로드를 사용해야 한다.
pub async fn push_price(creds: &Creds, sku: &str, price: i64) -> Result<String, String> {
    if price < 10 {
        return Err("쿠팡 판매가는 10원 이상이어야 합니다".into());
    }
    let ids = resolve_vendor_item_ids(creds, sku).await?;
    put_all_items(
        creds,
        &ids,
        |id| format!("{}/{}/prices/{}", VENDOR_ITEMS_PATH, id, price),
        &format!("판매가 {}원 반영", price),
    )
    .await
}

/// 판매중지/재개: PUT vendor-items/{id}/sales/stop | resume — 모든 아이템에 적용
pub async fn set_selling(creds: &Creds, sku: &str, on: bool) -> Result<String, String> {
    // 승인 진행 중 상품은 vendorItemId가 없어 resolve 단계에서 실패한다 — 원인을 정확히 안내
    if let Some(seller_id) = sku.trim().strip_prefix("sp-") {
        let (st, code) = product_status(creds, seller_id).await?;
        if code.is_none() {
            return Err(format!(
                "쿠팡 상품 승인이 완료되지 않아 조작할 수 없습니다 (현재 상태: {}). 승인이 끝난 뒤 상태확인으로 조작 코드를 저장해 주세요.",
                st
            ));
        }
    }
    let ids = resolve_vendor_item_ids(creds, sku).await?;
    let action = if on { "resume" } else { "stop" };
    put_all_items(
        creds,
        &ids,
        |id| format!("{}/{}/sales/{}", VENDOR_ITEMS_PATH, id, action),
        if on { "판매재개" } else { "판매중지" },
    )
    .await
}

/// 매출내역 응답을 settlements 행으로 정규화한다 (SET-001, 순수 함수 — 네트워크 없음).
/// 주문 1건이 아이템 여러 개를 가지므로 (주문, 아이템) 단위로 펼치고,
/// 수수료는 판매수수료 + 부가세를 합쳐 양수로 표기한다.
pub fn parse_revenue_entries(data: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for entry in data.as_array().cloned().unwrap_or_default() {
        let order_id = entry["orderId"].as_i64().unwrap_or(0);
        let sale_type = entry["saleType"].as_str().unwrap_or("SALE");
        let status = if sale_type.eq_ignore_ascii_case("REFUND") {
            "환불"
        } else {
            "정산예정"
        };
        let settle_date = entry["finalSettlementDate"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| entry["settlementDate"].as_str())
            .or_else(|| entry["recognitionDate"].as_str())
            .unwrap_or("")
            .to_string();
        for item in entry["items"].as_array().cloned().unwrap_or_default() {
            let vendor_item_id = item["vendorItemId"].as_i64().unwrap_or(0);
            let sale_amount = json_i64(&item["saleAmount"]).unwrap_or(0);
            // 수수료 = 판매수수료 + 부가세 (원장 표시는 양수로)
            let fee = json_i64(&item["serviceFee"]).unwrap_or(0)
                + json_i64(&item["serviceFeeVat"]).unwrap_or(0);
            let settlement_amount = json_i64(&item["settlementAmount"]).unwrap_or(0);
            let name = item["vendorItemName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| item["productName"].as_str())
                .unwrap_or("")
                .to_string();
            out.push(serde_json::json!({
                "settle_no": format!("CR-{}-{}", order_id, vendor_item_id),
                "order_no": order_id.to_string(),
                "product": name,
                "sales_amount": sale_amount,
                "fee": fee,
                "settle_amount": settlement_amount,
                "status": status,
                "settle_date": settle_date,
            }));
        }
    }
    out
}

/// 쿠팡 매출내역(정산 원장) — recognitionDate 범위(최대 31일, YYYY-MM-DD)로 조회.
/// 공식: GET /v2/providers/openapi/apis/api/v1/revenue-history
/// 반환: settlements 테이블에 넣을 정규화 행(주문×아이템 단위).
pub async fn revenue_history(
    creds: &Creds,
    date_from: &str,
    date_to: &str,
) -> Result<Vec<Value>, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let mut out: Vec<Value> = Vec::new();
    let mut token = String::new();
    // 안전핀 500페이지 (페이지당 50건)
    for _ in 0..500 {
        // token은 fetch_products/fetch_orders와 동일하게 원문 append (라이브 검증된 패턴)
        let query = format!(
            "vendorId={}&recognitionDateFrom={}&recognitionDateTo={}&maxPerPage=50&token={}",
            vendor_id, date_from, date_to, token
        );
        let body = api_get(
            creds,
            "/v2/providers/openapi/apis/api/v1/revenue-history",
            &query,
        )
        .await?;
        out.extend(parse_revenue_entries(&body["data"]));
        let has_next = body["hasNext"].as_bool().unwrap_or(false);
        token = body["nextToken"].as_str().unwrap_or("").to_string();
        if !has_next || token.is_empty() {
            break;
        }
    }
    Ok(out)
}

/// 쿠팡 반품/취소 요청 목록 조회 — GET v6 .../returnRequests (읽기 전용).
/// cancel_type: "RETURN"(반품, 기본) | "CANCEL"(취소). 날짜 범위 최대 31일(yyyy-MM-dd).
/// 반환: 프론트에서 쓸 정규화 행.
pub async fn return_cancel_requests(
    creds: &Creds,
    date_from: &str,
    date_to: &str,
    cancel_type: &str,
) -> Result<Vec<Value>, String> {
    let vendor_id = need(creds, "vendor_id", "쿠팡 업체코드(Vendor ID)")?.to_string();
    let path = format!(
        "/v2/providers/openapi/apis/api/v6/vendors/{}/returnRequests",
        vendor_id
    );
    let ct = if cancel_type.eq_ignore_ascii_case("CANCEL") {
        "CANCEL"
    } else {
        "RETURN"
    };
    // 라이브 검증: RETURN은 status 파라미터가 필수(없으면 400 "OrderId can't be null").
    // 전체 목록을 위해 반품 접수 상태값을 순회한다. CANCEL은 status 없이 조회된다.
    let statuses: Vec<&str> = if ct == "CANCEL" {
        vec![""]
    } else {
        vec!["RU", "UC", "CC", "PR"]
    };
    let mut out: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for st in statuses {
        let mut token = String::new();
        for _ in 0..200 {
            let mut query = format!(
                "createdAtFrom={}&createdAtTo={}&cancelType={}&maxPerPage=50",
                date_from, date_to, ct
            );
            if !st.is_empty() {
                query.push_str("&status=");
                query.push_str(st);
            }
            if !token.is_empty() {
                query.push_str("&nextToken=");
                query.push_str(&token);
            }
            let body = api_get(creds, &path, &query).await?;
            for r in body["data"].as_array().cloned().unwrap_or_default() {
                let rid = r["receiptId"].as_i64().unwrap_or(0);
                if rid != 0 && !seen.insert(rid) {
                    continue;
                }
            let items: Vec<Value> = r["returnItems"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|it| {
                    serde_json::json!({
                        "vendor_item_id": it["vendorItemId"].as_i64().unwrap_or(0),
                        "name": it["vendorItemName"].as_str().unwrap_or(""),
                        "cancel_count": it["cancelCount"].as_i64().unwrap_or(0),
                        "seller_product_id": it["sellerProductId"].as_i64().unwrap_or(0),
                    })
                })
                .collect();
            out.push(serde_json::json!({
                "receipt_id": r["receiptId"].as_i64().unwrap_or(0),
                "order_id": r["orderId"].as_i64().unwrap_or(0),
                "receipt_type": r["receiptType"].as_str().unwrap_or(""),
                "receipt_status": r["receiptStatus"].as_str().unwrap_or(""),
                "cancel_reason": r["cancelReason"].as_str().unwrap_or(""),
                "reason_code": r["reasonCode"].as_str().unwrap_or(""),
                "cancel_count_sum": r["cancelCountSum"].as_i64().unwrap_or(0),
                "created_at": r["createdAt"].as_str().unwrap_or(""),
                "items": items,
            }));
        }
            token = body["nextToken"].as_str().unwrap_or("").to_string();
            if token.is_empty() {
                break;
            }
        }
    }
    Ok(out)
}

/// 쿠팡 지급내역(월별 정산 요약) — revenueRecognitionYearMonth = "YYYY-MM".
/// 공식: GET /v2/providers/marketplace_openapi/apis/api/v1/settlement-histories
pub async fn settlement_summary(creds: &Creds, year_month: &str) -> Result<Value, String> {
    let query = format!("revenueRecognitionYearMonth={}", year_month);
    api_get(
        creds,
        "/v2/providers/marketplace_openapi/apis/api/v1/settlement-histories",
        &query,
    )
    .await
}

fn map_status(code: &str) -> String {
    match code {
        "ACCEPT" => "신규주문",
        "INSTRUCT" => "배송준비",
        "DEPARTURE" => "배송중",
        "DELIVERING" => "배송중",
        "FINAL_DELIVERY" => "배송완료",
        "NONE_TRACKING" => "배송완료",
        other => return other.to_string(),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn listing() -> NewListing {
        NewListing {
            name: "테스트 상품".into(),
            sku: "SKU-1".into(),
            price: 10000,
            stock: 5,
            image_url: "https://img.example.com/a.jpg".into(),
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
    fn free_shipping_return_charges_follow_coupang_rule() {
        let meta = CategoryMeta { notices: vec![], attrs: vec![] };
        let rc = ReturnCenter {
            code: "RC1".into(), name: "반품지".into(), contact: "02-000-0000".into(),
            zip: "12345".into(), addr: "서울".into(), addr_detail: "1층".into(),
        };
        let mut creds: Creds = HashMap::new();
        creds.insert("vendor_id".into(), "A00000000".into());

        // 기본값(무료배송 + 반품비 2500/교환 5000): 초도반품비가 반품비를 넘으면 승인반려
        let p = build_register_payload(&creds, &listing(), 80535, &meta, "OB1", &rc, "A00000000", "user");
        assert_eq!(p["deliveryChargeType"], "FREE");
        let ret = p["returnCharge"].as_i64().unwrap();
        let first = p["deliveryChargeOnReturn"].as_i64().unwrap();
        assert!(ret >= first, "무료배송: returnCharge({}) ≥ deliveryChargeOnReturn({})", ret, first);

        // 자동 최대 계산(무료배송, 상한 여유): 설정 원값 중 최대(교환배송비 5000)를 쓴다
        creds.insert("coupang_auto_return_max".into(), "Y".into());
        let p = build_register_payload(&creds, &listing(), 80535, &meta, "OB1", &rc, "A00000000", "user");
        assert_eq!(p["returnCharge"], 5000, "FREE 클램프 전의 설정 원값이 후보여야 함");
        assert_eq!(p["deliveryChargeOnReturn"], 5000);

        // 자동 최대 계산: 최저 조합가를 상한으로 반품비·초도반품비를 최대로 채운다
        let mut l = listing();
        l.option_combos = vec![super::super::OptionCombination {
            values: vec!["블랙".into()], extra_price: -8000, stock: 1,
            image_url: String::new(), sku: "B".into(),
        }];
        let p = build_register_payload(&creds, &l, 80535, &meta, "OB1", &rc, "A00000000", "user");
        assert_eq!(p["returnCharge"], 2000, "최저 조합가(10000-8000)가 상한");
        assert_eq!(p["deliveryChargeOnReturn"], 2000);

        // 유료배송 + 자동: 반품비는 설정 최대값, 초도반품비는 0 (고객이 이미 초도 부담)
        creds.insert("delivery_charge".into(), "3000".into());
        let p = build_register_payload(&creds, &listing(), 80535, &meta, "OB1", &rc, "A00000000", "user");
        assert_eq!(p["deliveryChargeType"], "NOT_FREE");
        assert_eq!(p["returnCharge"], 5000);
        assert_eq!(p["deliveryChargeOnReturn"], 0);
    }

    #[test]
    fn seller_product_status_maps_all_coupang_approval_stages() {
        // 쿠팡 공식 승인 단계(상태변경이력·목록 API 문서 기준) — 한글 statusName
        assert_eq!(map_seller_product_status("임시저장"), "임시저장");
        assert_eq!(map_seller_product_status("승인요청"), "승인대기");
        assert_eq!(map_seller_product_status("심사중"), "승인대기");
        assert_eq!(map_seller_product_status("승인대기중"), "승인대기");
        assert_eq!(map_seller_product_status("승인완료"), "승인완료");
        assert_eq!(map_seller_product_status("부분승인완료"), "부분승인완료");
        assert_eq!(map_seller_product_status("승인반려"), "승인반려");
        assert_eq!(map_seller_product_status("반려"), "승인반려");
        assert_eq!(map_seller_product_status("상품삭제"), "삭제됨");
    }

    #[test]
    fn seller_product_status_en_maps_official_status_codes() {
        // 상세 조회 응답의 영문 status 코드
        assert_eq!(map_seller_product_status_en("SAVED"), "임시저장");
        assert_eq!(map_seller_product_status_en("IN_REVIEW"), "승인대기");
        assert_eq!(map_seller_product_status_en("APPROVING"), "승인대기");
        assert_eq!(map_seller_product_status_en("APPROVED"), "승인완료");
        assert_eq!(
            map_seller_product_status_en("PARTIAL_APPROVED"),
            "부분승인완료"
        );
        assert_eq!(map_seller_product_status_en("DENIED"), "승인반려");
        assert_eq!(map_seller_product_status_en("DELETED"), "삭제됨");
    }

    #[test]
    fn seller_flow_status_prefers_korean_then_english() {
        // 한글 statusName이 정상이면 그 값, 빠졌으면 영문 status 코드로 폴
        assert_eq!(seller_flow_status("승인반려", "DENIED"), "승인반려");
        assert_eq!(seller_flow_status("", "DENIED"), "승인반려");
        assert_eq!(seller_flow_status("", "APPROVED"), "승인완료");
        assert_eq!(
            seller_flow_status("부분승인완료", "PARTIAL_APPROVED"),
            "부분승인완료"
        );
        assert_eq!(seller_flow_status("승인대기중", "APPROVING"), "승인대기");
    }

    #[test]
    fn json_i64_accepts_number_and_string() {
        assert_eq!(json_i64(&serde_json::json!(123)), Some(123));
        assert_eq!(json_i64(&serde_json::json!("456")), Some(456));
        assert_eq!(json_i64(&serde_json::json!(null)), None);
    }

    #[test]
    fn product_detail_reads_item_contents_and_deduplicates() {
        let data = serde_json::json!({
            "items": [
                {
                    "salePrice": 10000,
                    "contents": [{
                        "contentDetails": [
                            {"content": "<p>상품 설명</p>", "detailType": "TEXT"},
                            {"content": "vendor_inventory/detail.jpg", "detailType": "IMAGE"}
                        ]
                    }]
                },
                {
                    "salePrice": 10000,
                    "contents": [{
                        "contentDetails": [
                            {"content": "<p>상품 설명</p>", "detailType": "TEXT"}
                        ]
                    }]
                }
            ]
        });

        let detail = parse_product_detail(&data);
        assert_eq!(detail.detail_html.matches("<p>상품 설명</p>").count(), 1);
        assert!(detail.detail_html.contains(
            "<img src=\"https://image1.coupangcdn.com/image/vendor_inventory/detail.jpg\" style=\"max-width:100%\" />"
        ));
    }

    #[test]
    fn product_detail_supports_legacy_top_level_contents() {
        let data = serde_json::json!({
            "contents": [{
                "contentDetails": [{"content": "<p>구형 상세</p>", "detailType": "TEXT"}]
            }],
            "items": []
        });

        assert_eq!(parse_product_detail(&data).detail_html, "<p>구형 상세</p>");
    }

    #[test]
    fn product_detail_keeps_only_varying_attributes_as_options() {
        let data = serde_json::json!({
            "items": [
                {"salePrice":10000,"maximumBuyCount":0,"externalVendorSku":"BLACK",
                 "attributes":[
                    {"attributeTypeName":"사이즈","attributeValueName":"1인용"},
                    {"attributeTypeName":"소재","attributeValueName":"인조가죽"},
                    {"attributeTypeName":"색상","attributeValueName":"블랙"}]},
                {"salePrice":10000,"maximumBuyCount":5,"externalVendorSku":"BEIGE",
                 "attributes":[
                    {"attributeTypeName":"사이즈","attributeValueName":"1인용"},
                    {"attributeTypeName":"소재","attributeValueName":"인조가죽"},
                    {"attributeTypeName":"색상","attributeValueName":"베이지"}]}
            ]
        });
        let options: Value =
            serde_json::from_str(&parse_product_detail(&data).options_json).unwrap();
        assert_eq!(options["coupang"]["groups"].as_array().unwrap().len(), 1);
        assert_eq!(options["coupang"]["groups"][0]["title"], "색상");
        assert_eq!(options["coupang"]["combos"][0]["values"][0], "블랙");
        assert_eq!(options["coupang"]["combos"][0]["stock"], 0);
        assert_eq!(options["coupang"]["combos"][0]["sku"], "BLACK");
    }

    #[test]
    fn upload_payload_preserves_zero_option_stock() {
        let meta = fallback_meta();
        let mut l = listing();
        l.option_groups = vec![super::super::OptionGroup {
            title: "색상".into(),
            items: vec![super::super::ListingOption {
                value: "블랙".into(),
                extra_price: 0,
                stock: 0,
                image_url: String::new(),
            }],
        }];
        let items = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 2, false);
        assert_eq!(items[0]["maximumBuyCount"], 0);
    }

    #[test]
    fn upload_payload_without_options_has_one_complete_item() {
        let meta = fallback_meta();
        let l = listing();
        let items = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 2, false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["itemName"], "테스트 상품");
        assert_eq!(items[0]["originalPrice"], 10_000);
        assert_eq!(items[0]["salePrice"], 10_000);
        assert_eq!(items[0]["maximumBuyCount"], 5);
        assert_eq!(items[0]["externalVendorSku"], "SKU-1");
    }

    #[test]
    fn sale_price_reflected_in_sale_price_field() {
        let meta = fallback_meta();
        let mut l = listing();
        l.sale_price = 8000;
        let items = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 2, false);
        assert_eq!(items[0]["originalPrice"], 10000);
        assert_eq!(items[0]["salePrice"], 8000);
        // 할인가가 정가 이상이면 무시
        l.sale_price = 12000;
        let items = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 2, false);
        assert_eq!(items[0]["salePrice"], 10000);
    }

    #[test]
    fn overseas_flag_switches_item_fields() {
        let meta = fallback_meta();
        let l = listing();
        let domestic = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 2, false);
        assert_eq!(domestic[0]["overseasPurchased"], "NOT_OVERSEAS_PURCHASED");
        assert_eq!(domestic[0]["pccNeeded"], false);
        let overseas = build_items(&l, "테스트 상품", "<p>상세</p>", &meta, 15, true);
        assert_eq!(overseas[0]["overseasPurchased"], "OVERSEAS_PURCHASED");
        assert_eq!(overseas[0]["pccNeeded"], true);
        assert_eq!(overseas[0]["outboundShippingTimeDay"], 15);
    }

    #[test]
    fn required_documents_needs_flag_and_url() {
        let mut creds: Creds = HashMap::new();
        assert!(required_documents(&creds, false).is_empty());
        assert!(required_documents(&creds, true).is_empty());
        creds.insert(
            "invoice_url".into(),
            "https://doc.example.com/invoice.jpg".into(),
        );
        let docs = required_documents(&creds, true);
        assert_eq!(docs.len(), 1);
        assert_eq!(
            docs[0]["templateName"],
            "인보이스영수증(해외구매대행 선택시)"
        );
        assert_eq!(
            docs[0]["vendorDocumentPath"],
            "https://doc.example.com/invoice.jpg"
        );
    }

    #[test]
    fn display_name_uses_generated_brand_name_or_override() {
        let l = listing();
        let creds: Creds = HashMap::new();
        let payload = preview_register_payload(&creds, &l);
        assert_eq!(payload["sellerProductName"], "테스트 상품");
        assert_eq!(payload["displayProductName"], "브랜드 테스트 상품");

        let mut branded = listing();
        branded.name = "브랜드 테스트 상품".into();
        let branded_payload = preview_register_payload(&creds, &branded);
        assert_eq!(branded_payload["displayProductName"], "브랜드 테스트 상품");

        let mut override_creds: Creds = HashMap::new();
        override_creds.insert("coupang_display_name".into(), "쿠팡 노출용 이름".into());
        let override_payload = preview_register_payload(&override_creds, &l);
        assert_eq!(override_payload["displayProductName"], "쿠팡 노출용 이름");
        assert_eq!(override_payload["sellerProductName"], payload["sellerProductName"]);
    }

    #[test]
    fn display_name_validation_rules() {
        let l = listing();
        // 100자 초과 → error (등록 반려 규정), 홍보 문구 → warn
        let mut creds: Creds = HashMap::new();
        creds.insert(
            "coupang_display_name".into(),
            format!("무료배송 {}", "가".repeat(120)),
        );
        let payload = preview_register_payload(&creds, &l);
        // clean_name 후에도 100자 절단이 payload 빌더에서 적용되므로 길이 error는 안 나야 하고
        let display = payload["displayProductName"].as_str().unwrap();
        assert!(display.chars().count() <= 100, "빌더가 100자로 절단해야 함");
        let issues = validate_register_payload(&payload);
        let display_issues: Vec<_> = issues
            .iter()
            .filter(|i| i["path"] == "displayProductName")
            .collect();
        assert!(
            display_issues
                .iter()
                .any(|i| i["message"].as_str().unwrap_or("").contains("무료배송")),
            "노출상품명 홍보 문구 경고가 있어야 함: {:?}",
            display_issues
        );
    }

    #[test]
    fn creds_flag_accepts_y_true_1() {
        let mut creds: Creds = HashMap::new();
        assert!(!creds_flag(&creds, "overseas_purchase"));
        for v in ["Y", "y", "true", "1"] {
            creds.insert("overseas_purchase".into(), v.into());
            assert!(creds_flag(&creds, "overseas_purchase"), "{} 인식 실패", v);
        }
        creds.insert("overseas_purchase".into(), "N".into());
        assert!(!creds_flag(&creds, "overseas_purchase"));
    }

    fn spec(name: &str, data_type: &str, exposed: bool, group: &str) -> AttrSpec {
        AttrSpec {
            name: name.into(),
            data_type: data_type.into(),
            basic_unit: "NONE".into(),
            exposed,
            group: group.into(),
            required: true,
            usable_units: vec![],
        }
    }

    #[test]
    fn option_matches_attribute_ignoring_case_and_space() {
        let meta = CategoryMeta {
            notices: vec![],
            attrs: vec![
                spec("수량", "NUMBER", true, "NONE"),
                spec("Color", "STRING", true, "NONE"),
            ],
        };
        let attrs = build_attributes(&meta, " color ", "레드");
        assert_eq!(attrs[1]["attributeTypeName"], "Color");
        assert_eq!(attrs[1]["attributeValueName"], "레드");
        assert_eq!(attrs[0]["attributeValueName"], "1");
    }

    #[test]
    fn option_falls_back_to_first_purchase_attribute() {
        let meta = CategoryMeta {
            notices: vec![],
            attrs: vec![
                spec("개당 용량", "NUMBER", true, "NONE"),
                spec("향", "STRING", true, "NONE"),
                spec("종류", "STRING", false, "NONE"),
            ],
        };
        let attrs = build_attributes(&meta, "색상", "라벤더");
        assert_eq!(attrs[1]["attributeTypeName"], "향");
        assert_eq!(attrs[1]["attributeValueName"], "라벤더");
        assert_eq!(attrs[2]["attributeValueName"], "상세페이지 참조");
    }

    #[test]
    fn grouped_attributes_emit_first_only_and_can_take_option() {
        let meta = CategoryMeta {
            notices: vec![],
            attrs: vec![
                spec("의류 호수", "STRING", true, "1"),
                spec("사이즈", "STRING", true, "1"),
                spec("수량", "NUMBER", true, "NONE"),
            ],
        };
        // 그룹 "1"은 첫 속성(의류 호수)만 출력되고, 옵션명 "사이즈"는 미출력 속성이므로
        // 첫 구매옵션인 "의류 호수"가 옵션값을 받는다
        let attrs = build_attributes(&meta, "사이즈", "100(L)");
        assert_eq!(attrs.len(), 2);
        assert_eq!(attrs[0]["attributeTypeName"], "의류 호수");
        assert_eq!(attrs[0]["attributeValueName"], "100(L)");
        assert_eq!(attrs[1]["attributeTypeName"], "수량");
    }


    /// UT-P1-005 (SET-001): 정산 원장 파싱이 주문×아이템으로 펼쳐지고
    /// 수수료·상태·정산일이 fixture와 일치하며 중복 식별자가 생기지 않는다.
    #[test]
    fn revenue_history_rows_match_the_fixture_and_stay_unique() {
        let data = serde_json::json!([
            {
                "orderId": 5001,
                "saleType": "SALE",
                "recognitionDate": "2026-07-01",
                "finalSettlementDate": "2026-07-15",
                "items": [
                    {
                        "vendorItemId": 9001,
                        "vendorItemName": "블랙 티셔츠",
                        "saleAmount": 20000,
                        "serviceFee": 2000,
                        "serviceFeeVat": 200,
                        "settlementAmount": 17800
                    },
                    {
                        "vendorItemId": 9002,
                        "productName": "화이트 티셔츠",
                        "saleAmount": "15000",
                        "serviceFee": "1500",
                        "serviceFeeVat": "150",
                        "settlementAmount": "13350"
                    }
                ]
            },
            {
                // 환불 건 — 상태가 구분되고 최종정산일이 없으면 인식일로 대체
                "orderId": 5002,
                "saleType": "REFUND",
                "recognitionDate": "2026-07-03",
                "items": [{
                    "vendorItemId": 9003,
                    "vendorItemName": "반품 상품",
                    "saleAmount": -10000,
                    "serviceFee": -1000,
                    "serviceFeeVat": -100,
                    "settlementAmount": -8900
                }]
            },
            // 아이템이 없는 주문은 행을 만들지 않는다
            { "orderId": 5003, "saleType": "SALE", "items": [] }
        ]);

        let rows = parse_revenue_entries(&data);
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0]["settle_no"], "CR-5001-9001");
        assert_eq!(rows[0]["order_no"], "5001");
        assert_eq!(rows[0]["product"], "블랙 티셔츠");
        assert_eq!(rows[0]["sales_amount"], 20000);
        assert_eq!(rows[0]["fee"], 2200, "수수료 = 판매수수료 + 부가세");
        assert_eq!(rows[0]["settle_amount"], 17800);
        assert_eq!(rows[0]["status"], "정산예정");
        assert_eq!(rows[0]["settle_date"], "2026-07-15");

        // 문자열 금액도 숫자로 정규화되고, 상품명은 productName으로 폴백한다
        assert_eq!(rows[1]["product"], "화이트 티셔츠");
        assert_eq!(rows[1]["sales_amount"], 15000);
        assert_eq!(rows[1]["fee"], 1650);

        // 환불 건
        assert_eq!(rows[2]["status"], "환불");
        assert_eq!(rows[2]["settle_date"], "2026-07-03", "최종정산일이 없으면 인식일");
        assert_eq!(rows[2]["settle_amount"], -8900);

        // 정산 식별자는 (주문, 아이템)마다 유일하다
        let mut keys: Vec<&str> = rows.iter().map(|r| r["settle_no"].as_str().unwrap()).collect();
        let total = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), total, "중복 정산 식별자가 생겼다");

        // 합계는 fixture와 일치한다
        let sales: i64 = rows.iter().map(|r| r["sales_amount"].as_i64().unwrap()).sum();
        let fees: i64 = rows.iter().map(|r| r["fee"].as_i64().unwrap()).sum();
        let settle: i64 = rows.iter().map(|r| r["settle_amount"].as_i64().unwrap()).sum();
        assert_eq!(sales, 25_000);
        assert_eq!(fees, 2_750);
        assert_eq!(settle, 22_250);
    }

    /// UT-P1-005 (SET-001): 빈 응답·형식 이상에도 행을 만들어내지 않는다.
    #[test]
    fn revenue_history_handles_empty_and_malformed_payloads() {
        for data in [
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!("data"),
            serde_json::json!([{ "orderId": 1 }]),
            serde_json::json!([{ "items": "not-an-array" }]),
        ] {
            assert!(parse_revenue_entries(&data).is_empty(), "{data}");
        }

        // 금액 키가 없으면 0으로 채우되 행 자체는 만든다
        let rows = parse_revenue_entries(&serde_json::json!([{
            "orderId": 7,
            "items": [{ "vendorItemId": 8 }]
        }]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sales_amount"], 0);
        assert_eq!(rows[0]["fee"], 0);
        assert_eq!(rows[0]["settle_amount"], 0);
        assert_eq!(rows[0]["settle_date"], "");
        assert_eq!(rows[0]["product"], "");
    }

    fn full_creds() -> Creds {
        let mut c: Creds = HashMap::new();
        c.insert("vendor_id".into(), "A00012345".into());
        c.insert("vendor_user_id".into(), "wing_user".into());
        c
    }

    /// UT-P0-011 (REG-003): 필수값이 빠지면 HTTP 요청 전에 어떤 값이 없는지 명시하고 실패한다.
    /// preflight는 네트워크를 쓰지 않는 순수 함수라 API 호출 수는 정의상 0이다.
    #[test]
    fn register_preflight_rejects_each_missing_requirement_before_any_request() {
        // 정상 조합 — 필요한 자격증명을 그대로 돌려준다
        assert_eq!(
            preflight_register(&full_creds(), &listing()).unwrap(),
            ("A00012345", "wing_user")
        );

        // 업체코드·WING ID 누락과 공백 — 어떤 값이 없는지 이름으로 안내한다
        for (key, label) in [
            ("vendor_id", "업체코드"),
            ("vendor_user_id", "WING 로그인 ID"),
        ] {
            let mut creds = full_creds();
            creds.remove(key);
            let err = preflight_register(&creds, &listing()).unwrap_err();
            assert!(err.contains(label), "{key} 누락 안내: {err}");

            let mut creds = full_creds();
            creds.insert(key.into(), "   ".into());
            assert!(preflight_register(&creds, &listing())
                .unwrap_err()
                .contains(label));
        }

        // 대표이미지 누락
        let mut no_image = listing();
        no_image.image_url = " ".into();
        assert!(preflight_register(&full_creds(), &no_image)
            .unwrap_err()
            .contains("썸네일"));

        // 판매가 하한 — 10원 미만은 등록하지 않는다
        for price in [0, 9, -100] {
            let mut cheap = listing();
            cheap.price = price;
            assert!(
                preflight_register(&full_creds(), &cheap)
                    .unwrap_err()
                    .contains("10원 이상"),
                "판매가 {price}는 거부되어야 한다"
            );
        }
        let mut ten = listing();
        ten.price = 10;
        assert!(preflight_register(&full_creds(), &ten).is_ok());

        // 노출 카테고리 코드를 직접 지정했다면 숫자여야 한다
        let mut creds = full_creds();
        creds.insert("display_category_code".into(), "패션잡화".into());
        assert!(preflight_register(&creds, &listing())
            .unwrap_err()
            .contains("숫자여야"));
        // 비워 두면 자동추천 경로이므로 통과한다
        creds.insert("display_category_code".into(), "  ".into());
        assert!(preflight_register(&creds, &listing()).is_ok());
        creds.insert("display_category_code".into(), "80000002".into());
        assert!(preflight_register(&creds, &listing()).is_ok());
    }
}
