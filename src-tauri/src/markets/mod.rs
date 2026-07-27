use std::collections::HashMap;

pub mod coupang;
pub mod domeme;
pub mod naver;

/// 마켓에서 수집한 주문 1건 (계정 귀속 전의 공통 형태)
#[derive(Debug, Clone, Default)]
pub struct FetchedOrder {
    pub order_no: String,
    pub product: String,
    pub qty: i64,
    pub amount: i64,
    pub buyer: String,
    pub status: String,
    pub date: String,
    /// 수취인명 / 연락처 / 배송지 / 배송요청사항 — 마켓이 제공하는 범위만 채움
    pub receiver: String,
    pub phone: String,
    pub address: String,
    pub memo: String,
}

/// 마켓에서 수집한 상품 1건
#[derive(Debug, Clone)]
pub struct FetchedProduct {
    pub name: String,
    pub sku: String,
    pub price: i64,
    pub stock: i64,
    pub status: String,
    /// 대표이미지(썸네일) URL — 마켓이 제공하지 않으면 빈 문자열
    pub image_url: String,
    /// 상세 조회 키 — 네이버 originProductNo / 쿠팡 sellerProductId. 빈 값이면 상세 보강 불가
    pub origin_no: String,
    /// 상세페이지 HTML (상세 보강으로 채움)
    pub detail_html: String,
    /// 추가 이미지 URL 목록 (대표 제외)
    pub images: Vec<String>,
    /// 원본상품 옵션 스키마 JSON — {"naver":{groups,combos},"coupang":{...}} (빈 문자열이면 옵션 없음)
    pub options_json: String,
    /// 등록정보 JSON — 카테고리·배송비·브랜드 등 registration 키 (빈 문자열이면 없음)
    pub registration_json: String,
}

/// 상품 상세 보강 결과 — 목록 수집 후 상품별 상세 API로 채운다
#[derive(Debug, Clone, Default)]
pub struct ProductDetail {
    pub detail_html: String,
    pub price: Option<i64>,
    pub stock: Option<i64>,
    pub image_url: String,
    pub images: Vec<String>,
    pub options_json: String,
    /// registration 자유 필드 — naver_category_id/coupang_category_code, delivery_charge,
    /// free_ship_over_amount, return_charge, exchange_charge, brand, manufacturer, naver_keywords …
    pub registration: serde_json::Map<String, serde_json::Value>,
}

/// 옵션 조합들을 원본상품 optionsJson({"naver":{groups,combos},"coupang":{...}})으로 변환.
/// group_titles는 축 이름(색상/사이즈 …), combos는 (values, sku, extra_price, stock).
pub fn options_json_from_combos(
    group_titles: &[String],
    combos: &[(Vec<String>, String, i64, i64)],
) -> String {
    if combos.is_empty() {
        return String::new();
    }
    let axis_count = combos.iter().map(|c| c.0.len()).max().unwrap_or(0);
    let mut groups = Vec::new();
    for axis in 0..axis_count {
        let title = group_titles
            .get(axis)
            .cloned()
            .unwrap_or_else(|| format!("옵션{}", axis + 1));
        let mut seen = Vec::new();
        for c in combos {
            if let Some(v) = c.0.get(axis) {
                if !v.is_empty() && !seen.contains(v) {
                    seen.push(v.clone());
                }
            }
        }
        groups.push(serde_json::json!({
            "title": title,
            "items": seen.iter().map(|v| serde_json::json!({ "value": v })).collect::<Vec<_>>(),
        }));
    }
    let combo_vals: Vec<serde_json::Value> = combos
        .iter()
        .map(|(values, sku, price, stock)| {
            serde_json::json!({
                "values": values, "sku": sku, "price": price, "stock": stock,
                "image": "", "imageName": ""
            })
        })
        .collect();
    let side = serde_json::json!({ "groups": groups, "combos": combo_vals });
    serde_json::json!({ "naver": side, "coupang": side }).to_string()
}

/// 상품 옵션 1개 (옵션값 단위)
#[derive(Debug, Clone)]
pub struct ListingOption {
    pub value: String,
    pub extra_price: i64,
    pub stock: i64,
    pub image_url: String,
}

/// 옵션 그룹 (조합형 옵션의 한 축, 예: 색상 — 최대 3그룹)
#[derive(Debug, Clone)]
pub struct OptionGroup {
    pub title: String,
    pub items: Vec<ListingOption>,
}

/// 옵션 조합 1개 — 그룹 값들의 데카르트 곱. 마켓별 표현으로 변환하는 공통 중간 형태.
#[derive(Debug, Clone)]
pub struct OptionCombination {
    /// 그룹 순서대로의 옵션값 (1~3개)
    pub values: Vec<String>,
    pub extra_price: i64,
    pub stock: i64,
    pub image_url: String,
    /// 조합 개별 SKU — 비어 있으면 마켓 어댑터가 기본 SKU에서 파생(예: {sku}-{n})
    pub sku: String,
}

/// 마켓에 새로 등록할 상품
#[derive(Debug, Clone)]
pub struct NewListing {
    pub name: String,
    pub sku: String,
    pub price: i64,
    pub stock: i64,
    /// 대표이미지(썸네일) URL — 상품등록 시 필수
    pub image_url: String,
    /// 상세페이지 HTML — 비어 있으면 기본 문구 사용
    pub detail_html: String,
    /// 상품 공통 브랜드/제조사. 비어 있으면 계정 기본값을 사용한다.
    pub brand: String,
    pub manufacturer: String,
    /// 검색 노출 키워드. 마켓별 제한은 각 어댑터에서 적용한다.
    pub keywords: Vec<String>,
    /// 대표이미지 외 추가 이미지 URL (최대 9개 사용).
    pub additional_images: Vec<String>,
    /// 옵션 그룹 (최대 3개, 그룹 간 조합으로 등록). 비어 있으면 옵션 없음
    pub option_groups: Vec<OptionGroup>,
    /// 조합별 직접 입력값 (추가금·재고·이미지·SKU). 비어 있으면 그룹 값에서 파생
    pub option_combos: Vec<OptionCombination>,
    /// 할인 판매가 (0이면 할인 없음). price보다 작을 때만 유효 —
    /// 네이버는 즉시할인(customerBenefit), 쿠팡은 salePrice로 반영된다.
    pub sale_price: i64,
}

impl NewListing {
    /// 값이 있는 그룹명 목록 (조합 값 순서와 동일, 최대 3개)
    pub fn option_group_titles(&self) -> Vec<String> {
        self.option_groups
            .iter()
            .filter(|g| !g.items.is_empty())
            .take(3)
            .enumerate()
            .map(|(i, g)| {
                let t = g.title.trim();
                if t.is_empty() {
                    format!("옵션{}", i + 1)
                } else {
                    t.to_string()
                }
            })
            .collect()
    }

    /// 옵션 조합 목록 — 조합별 직접 입력값(option_combos)이 있으면 그대로 사용.
    /// 없으면 그룹에서 파생: 추가금은 그룹 값 합산,
    /// 재고는 1그룹 값 기준이며 2·3그룹 값은 입력(>0)된 경우에만 최소값으로 반영,
    /// 이미지는 조합에 포함된 값 중 첫 번째로 지정된 것.
    pub fn option_combinations(&self) -> Vec<OptionCombination> {
        if !self.option_combos.is_empty() {
            return self
                .option_combos
                .iter()
                .filter(|c| !c.values.is_empty())
                .cloned()
                .collect();
        }
        let groups: Vec<&OptionGroup> = self
            .option_groups
            .iter()
            .filter(|g| !g.items.is_empty())
            .take(3)
            .collect();
        if groups.is_empty() {
            return vec![];
        }
        let mut combos = vec![OptionCombination {
            values: vec![],
            extra_price: 0,
            stock: i64::MAX,
            image_url: String::new(),
            sku: String::new(),
        }];
        for (gi, g) in groups.iter().enumerate() {
            let mut next = Vec::with_capacity(combos.len() * g.items.len());
            for c in &combos {
                for o in &g.items {
                    let mut n = c.clone();
                    n.values.push(o.value.clone());
                    n.extra_price += o.extra_price;
                    if gi == 0 || o.stock > 0 {
                        n.stock = n.stock.min(o.stock.max(0));
                    }
                    if n.image_url.is_empty() && !o.image_url.trim().is_empty() {
                        n.image_url = o.image_url.trim().to_string();
                    }
                    next.push(n);
                }
            }
            combos = next;
        }
        for c in &mut combos {
            if c.stock == i64::MAX {
                c.stock = self.stock.max(0);
            }
        }
        combos
    }
}

/// 마켓 카테고리 (전체 카테고리 동기화용)
#[derive(Debug, Clone, serde::Serialize)]
pub struct MarketCategory {
    pub code: String,
    pub name: String,
    /// 전체 경로 (A>B>C)
    pub full_name: String,
    pub leaf: bool,
}

/// 상품등록 성공 결과
#[derive(Debug, Clone)]
pub struct RegisteredProduct {
    /// 마켓이 발급한 상품번호 (없을 수 있음)
    pub market_product_no: Option<String>,
    pub message: String,
}

pub type Creds = HashMap<String, String>;

/// 마켓 공통 상품명 정리 — 이모지·HTML 꺾쇠 제거, 연속 공백 정리, 앞뒤 공백 제거.
/// 마켓별 길이 제한(3사 모두 100자)은 각 어댑터에서 적용한다.
pub fn clean_name(name: &str) -> String {
    let mut stripped = String::with_capacity(name.len());
    for ch in name.chars() {
        let c = ch as u32;
        let emoji = (0x1F000..=0x1FAFF).contains(&c)
            || (0x2600..=0x27BF).contains(&c)
            || c == 0xFE0F
            || c == 0x200D;
        if emoji || ch == '<' || ch == '>' {
            continue;
        }
        stripped.push(ch);
    }
    let mut cleaned = String::with_capacity(stripped.len());
    let mut prev_space = false;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
            }
            prev_space = true;
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    cleaned.trim().to_string()
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn clean_name_strips_forbidden() {
        assert_eq!(
            super::clean_name("  멋진 🔥 <티셔츠>   오버핏  "),
            "멋진 티셔츠 오버핏"
        );
    }
}

/// 상품명 공통 규격 검사 — 마켓 공통 금지·주의 사항을 이슈 목록으로 반환.
/// (이모지·꺾쇠는 등록 시 clean_name이 자동 제거하므로 여기서는 홍보문구·반복단어를 본다)
pub fn validate_product_name(name: &str) -> Vec<(String, String)> {
    let mut issues: Vec<(String, String)> = Vec::new();
    // 홍보성 금지 문구 — 심사 반려 사유가 되는 대표 표현
    const BANNED: [&str; 8] = [
        "무료배송",
        "최저가",
        "사은품",
        "당일발송",
        "핫딜",
        "세일",
        "특가",
        "이벤트",
    ];
    for b in BANNED {
        if name.contains(b) {
            issues.push((
                "warn".into(),
                format!(
                    "상품명에 홍보 문구 \"{}\" 포함 — 마켓 심사에서 반려될 수 있습니다",
                    b
                ),
            ));
        }
    }
    // 같은 단어 반복 (2글자 이상 단어 3회 이상) — 어뷰징 판정 위험
    let words: Vec<&str> = name.split_whitespace().collect();
    let mut counted: Vec<&str> = Vec::new();
    for w in &words {
        if w.chars().count() >= 2 && !counted.contains(w) {
            let n = words.iter().filter(|x| *x == w).count();
            if n >= 3 {
                issues.push((
                    "warn".into(),
                    format!(
                        "상품명에 \"{}\" {}회 반복 — 검색 어뷰징으로 판정될 수 있습니다",
                        w, n
                    ),
                ));
            }
            counted.push(w);
        }
    }
    issues
}

pub fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

fn need<'a>(creds: &'a Creds, key: &str, label: &str) -> Result<&'a str, String> {
    match creds.get(key).map(|s| s.trim()) {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err(format!(
            "{} 값이 비어 있습니다. 마켓연동에서 저장해 주세요.",
            label
        )),
    }
}

/// 마켓 이름으로 주문 수집 디스패치. 최근 24시간 기준.
pub async fn fetch_orders(market: &str, creds: &Creds) -> Result<Vec<FetchedOrder>, String> {
    match market {
        "스마트스토어" => naver::fetch_orders(creds).await,
        "쿠팡" => coupang::fetch_orders(creds).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 이름으로 주문 상태 변경 디스패치.
/// action: "confirm"(발주확인→배송준비) | "dispatch"(발송처리→배송중, courier/tracking 필수)
///       | "cancel_approve"(취소승인) | "return_approve"(반품승인)
///       | "exchange_dispatch"(교환 재배송 — 네이버, courier/tracking 필수)
pub async fn order_action(
    market: &str,
    creds: &Creds,
    action: &str,
    order_no: &str,
    courier: &str,
    tracking_no: &str,
) -> Result<(), String> {
    match market {
        "스마트스토어" => match action {
            "confirm" => naver::confirm_order(creds, order_no).await,
            "dispatch" => naver::dispatch_order(creds, order_no, courier, tracking_no).await,
            "cancel_approve" => naver::approve_cancel(creds, order_no).await,
            "return_approve" => naver::approve_return(creds, order_no).await,
            "exchange_dispatch" => {
                naver::dispatch_exchange(creds, order_no, courier, tracking_no).await
            }
            _ => Err(format!("지원하지 않는 주문 액션: {}", action)),
        },
        "쿠팡" => match action {
            "confirm" => coupang::acknowledge_order(creds, order_no).await,
            "dispatch" => coupang::dispatch_order(creds, order_no, courier, tracking_no).await,
            "cancel_approve" => {
                Err("쿠팡 취소요청 승인은 API 미지원입니다 — 쿠팡 WING에서 처리해 주세요".into())
            }
            "return_approve" => coupang::approve_return(creds, order_no).await,
            "exchange_dispatch" => {
                Err("쿠팡 교환 재배송은 API 미지원입니다 — 쿠팡 WING에서 처리해 주세요".into())
            }
            _ => Err(format!("지원하지 않는 주문 액션: {}", action)),
        },
        m => Err(format!(
            "{}는 주문 상태 변경 API를 지원하지 않습니다 (수집만 가능)",
            m
        )),
    }
}

/// 마켓 이름으로 상품 목록 수집 디스패치.
pub async fn fetch_products(
    market: &str,
    creds: &Creds,
    _known_skus: &[String],
) -> Result<Vec<FetchedProduct>, String> {
    match market {
        "스마트스토어" => naver::fetch_products(creds).await,
        "쿠팡" => coupang::fetch_products(creds).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 이름으로 상품 상세(상세페이지 HTML·이미지·옵션) 조회 디스패치.
/// key는 목록 수집이 채운 origin_no (네이버 originProductNo / 쿠팡 sellerProductId).
pub async fn fetch_product_detail(
    market: &str,
    creds: &Creds,
    key: &str,
) -> Result<ProductDetail, String> {
    match market {
        "스마트스토어" => naver::fetch_product_detail(creds, key).await,
        "쿠팡" => coupang::fetch_product_detail(creds, key).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 이름으로 상품등록 디스패치.
/// 카테고리·이미지·출고지 등 계정 단위 등록 기본값은 creds 맵에 함께 저장되어 있다.
pub async fn register_product(
    market: &str,
    creds: &Creds,
    listing: &NewListing,
) -> Result<RegisteredProduct, String> {
    match market {
        "스마트스토어" => naver::register_product(creds, listing).await,
        "쿠팡" => coupang::register_product(creds, listing).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 기존 마켓 상품 전체 수정 — 상세페이지·옵션·이미지·가격·재고를 원본 기준으로 반영한다.
/// 네이버는 즉시 반영, 쿠팡은 수정도 승인 절차를 다시 거친다.
pub async fn update_listing(
    market: &str,
    creds: &Creds,
    sku: &str,
    listing: &NewListing,
) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::update_listing(creds, sku, listing).await,
        "쿠팡" => coupang::update_listing(creds, sku, listing).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓에 재고수량 반영 (SKU 기준). 반환값은 사용자에게 보여줄 결과 메시지.
pub async fn push_stock(
    market: &str,
    creds: &Creds,
    sku: &str,
    stock: i64,
) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::push_stock(creds, sku, stock).await,
        "쿠팡" => coupang::push_stock(creds, sku, stock).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 판매가 반영 (SKU 기준)
pub async fn push_price(
    market: &str,
    creds: &Creds,
    sku: &str,
    price: i64,
) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::push_price(creds, sku, price).await,
        "쿠팡" => coupang::push_price(creds, sku, price).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 판매가와 할인가를 한 쌍으로 반영한다.
/// 쿠팡은 sellerProductId, 스마트스토어는 기존 SKU/원상품 식별자를 사용한다.
pub async fn push_prices(
    market: &str,
    creds: &Creds,
    sku: &str,
    price: i64,
    sale_price: i64,
) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::push_prices(creds, sku, price, sale_price).await,
        "쿠팡" => coupang::push_prices(creds, sku, price, sale_price).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 상품 삭제 (SKU 기준) — 쿠팡은 판매중지 후 삭제 규정을 내부에서 처리
pub async fn delete_listing(market: &str, creds: &Creds, sku: &str) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::delete_product(creds, sku).await,
        "쿠팡" => coupang::delete_product(creds, sku).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 마켓 판매상태 변경 — on=true 판매재개, on=false 판매중지(품절)
pub async fn set_selling(
    market: &str,
    creds: &Creds,
    sku: &str,
    on: bool,
) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::set_selling(creds, sku, on).await,
        "쿠팡" => coupang::set_selling(creds, sku, on).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

/// 자격증명 유효성 확인 (실제 API 호출)
pub async fn test_connection(market: &str, creds: &Creds) -> Result<String, String> {
    match market {
        "스마트스토어" => naver::test_connection(creds).await,
        "쿠팡" => coupang::test_connection(creds).await,
        _ => Err(format!("지원하지 않는 마켓: {}", market)),
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;

    fn empty() -> Creds {
        Creds::new()
    }

    /// UT-P1-026 (COM-003): 지원하지 않는 마켓은 어떤 디스패치에서도
    /// 네트워크 호출 없이 같은 형식의 명시 오류를 돌려준다.
    #[tokio::test]
    async fn unsupported_markets_are_rejected_by_every_dispatch() {
        let listing = NewListing {
            name: "상품".into(),
            sku: "SKU-1".into(),
            price: 10_000,
            stock: 1,
            image_url: "https://img/a.jpg".into(),
            detail_html: "<p>상세</p>".into(),
            brand: String::new(),
            manufacturer: String::new(),
            keywords: vec![],
            additional_images: vec![],
            option_groups: vec![],
            option_combos: vec![],
            sale_price: 0,
        };
        for market in ["11번가", "지마켓", "", "SMARTSTORE", "스마트스토어 "] {
            let creds = empty();
            fn expect<T>(market: &str, result: Result<T, String>) {
                let err = match result {
                    Err(e) => e,
                    Ok(_) => panic!("{market}는 거부되어야 한다"),
                };
                assert!(
                    err.contains("지원하지 않는 마켓"),
                    "{market}: 예상과 다른 오류 — {err}"
                );
            }
            expect(market, fetch_orders(market, &creds).await);
            expect(market, fetch_products(market, &creds, &[]).await);
            expect(market, fetch_product_detail(market, &creds, "1").await);
            expect(market, register_product(market, &creds, &listing).await);
            expect(market, update_listing(market, &creds, "SKU-1", &listing).await);
            expect(market, push_stock(market, &creds, "SKU-1", 1).await);
            expect(market, push_price(market, &creds, "SKU-1", 1000).await);
            expect(market, push_prices(market, &creds, "SKU-1", 1000, 900).await);
            expect(market, delete_listing(market, &creds, "SKU-1").await);
            expect(market, set_selling(market, &creds, "SKU-1", false).await);
            expect(market, test_connection(market, &creds).await);

            // 주문 액션은 "수집만 가능"이라는 별도 안내를 준다
            let err = order_action(market, &creds, "confirm", "1", "", "")
                .await
                .expect_err("주문 액션도 거부되어야 한다");
            assert!(err.contains("주문 상태 변경 API를 지원하지 않습니다"), "{err}");
        }
    }

    /// UT-P1-003 (ORD-003, ORD-004): 마켓×액션 표에서 지원하지 않는 조합은
    /// API를 부르지 않고 거부하며, 쿠팡 미지원 액션은 WING 처리 안내를 준다.
    #[tokio::test]
    async fn order_actions_follow_the_market_support_table() {
        let creds = empty();

        // 쿠팡이 API로 지원하지 않는 액션 — WING 안내
        for action in ["cancel_approve", "exchange_dispatch"] {
            let err = order_action("쿠팡", &creds, action, "ORDER-1", "CJ", "123")
                .await
                .expect_err("쿠팡 미지원 액션");
            assert!(err.contains("WING"), "{action}: {err}");
            assert!(err.contains("미지원"), "{action}: {err}");
        }

        // 두 마켓 모두 정의되지 않은 액션은 명시 오류
        for market in ["스마트스토어", "쿠팡"] {
            for action in ["", "approve", "delete", "CONFIRM"] {
                let err = order_action(market, &creds, action, "ORDER-1", "", "")
                    .await
                    .expect_err("정의되지 않은 액션");
                assert!(
                    err.contains("지원하지 않는 주문 액션"),
                    "{market}/{action}: {err}"
                );
            }
        }

        // 발송처리는 택배사·송장번호가 없으면 어느 마켓에서도 요청 전에 막힌다
        for market in ["스마트스토어", "쿠팡"] {
            for (courier, tracking) in [("", ""), ("CJ", ""), ("", "123"), ("  ", "  ")] {
                let err = order_action(market, &creds, "dispatch", "ORDER-1", courier, tracking)
                    .await
                    .expect_err("송장 누락");
                assert!(
                    err.contains("택배사와 송장번호가 필요합니다"),
                    "{market} {courier:?}/{tracking:?}: {err}"
                );
            }
        }

        // 네이버 교환 재배송도 같은 필수값 규칙을 따른다
        let err = order_action("스마트스토어", &creds, "exchange_dispatch", "ORDER-1", "", "")
            .await
            .expect_err("교환 재배송 송장 누락");
        assert!(err.contains("택배사와 송장번호가 필요합니다"), "{err}");
    }
}
