# 네이버 커머스API — 상품등록 중심 정리

- 출처: apicenter.commerce.naver.com/docs/commerce-api/current (2026-07-11 수집, v2.82.0)
- 베이스: `https://api.commerce.naver.com/external`

## 인증 (OAuth2 client_credentials + bcrypt 전자서명)
`POST /v1/oauth2/token` (form)
- client_id, timestamp(ms), grant_type=client_credentials, type=SELF
- client_secret_sign = base64url( bcrypt_hash(password=`{client_id}_{timestamp}`, salt=client_secret) )
- client_secret은 `$2a$`로 시작하는 bcrypt MCF salt 문자열
- 토큰 유효 3시간 (expires_in 10799)

## (v2) 상품 등록
`POST /v2/products`
- BAD_REQUEST 시 invalidInputs가 없거나 부정확할 수 있음 → message로 판단 권장

### originProduct (원상품) 핵심 구조
```
originProduct:
  statusType: "SALE"            # 등록 시 SALE만 가능
  leafCategoryId: 리프 카테고리 ID
  name: 상품명 (최대 100자)
  detailContent: 상세 HTML
  images:
    representativeImage: { url }   # 대표 1장
    optionalImages: [{ url } x 최대 9]   # 총 10장
  salePrice / stockQuantity
  sellerManagementCode: 판매자 관리코드(SKU)
  detailAttribute:
    naverShoppingSearchInfo: { manufacturerName, brandName }
    originAreaInfo: { originAreaCode }   # 예: 0200037(국산 기타)
    afterServiceInfo: { afterServiceTelephoneNumber, afterServiceGuideContent }
    minorPurchasable: true
    optionInfo:                      # 옵션 (단독형 simpleOptions / 조합형 optionCombinations)
      optionCombinationSortType, optionCombinations: [{ optionName1, price, stockQuantity, sellerManagerCode }]
    seoInfo: { pageTitle, metaDescription, sellerTags: [{ text }] }  # 태그 최대 10개
    productInfoProvidedNotice: { productInfoProvidedNoticeType, ... }  # 고시정보
  deliveryInfo: { deliveryType, deliveryAttributeType, deliveryFee{...}, claimDeliveryInfo{...} }
smartstoreChannelProduct: { naverShoppingRegistration: true, channelProductDisplayStatusType: "ON" }
```

### ⚠️ 이미지 규칙 (중요)
- **외부 URL 직접 사용 불가** — 반드시 이미지 업로드 API 선행:
  `POST /v1/product-images/upload` (multipart, 최대 10개 파일) → `shop-phinf.pstatic.net` URL 반환
- 반환된 URL만 representativeImage/optionalImages에 사용 가능

## 연관 API
| 용도 | 엔드포인트 |
|---|---|
| 전체 카테고리 | `GET /v1/categories` (일괄 ~5,800개, id/name/wholeCategoryName/last) |
| 카테고리별 속성 | `GET /v1/product-attributes/attributes?categoryId=` |
| 고시정보 상품군 | `GET /v1/products-for-provided-notice` |
| 원산지 코드 | `GET /v1/product-origin-areas` (0200037=국산 기타) |
| **추천 태그** | `GET /v2/tags/recommend-tags/{keyword}` |
| **제한 태그 검사** | `GET /v2/tags/restricted-tags?tags=` |
| 상품 목록 | `POST /v1/products/search` (페이징) |
| 옵션 재고 변경 | 상품 옵션 재고 변경 API |
| 판매 상태 변경 | `PUT /v1/products/origin-products/{no}/change-status` |
| 주문 변경 조회 | `GET /v1/pay-order/seller/product-orders/last-changed-statuses` → 상세 2단계 |

## DTA 구현 메모 (src-tauri/src/markets/naver.rs)
- make_sign(): pwhash::bcrypt::hash_with + base64 URL_SAFE — 공식 Java 예제 벡터로 유닛 테스트 검증됨
- register_product(): 대표+추가 9장 전부 upload_image() 경유 후 등록 (총 10장)
- 검색 태그: sanitize_seller_tags()가 공백 제거(네이버 태그는 띄어쓰기 불가)·중복 제거·최대 10개 적용,
  check_restricted_tags()(GET /v2/tags/restricted-tags)로 제한 태그를 등록 전에 자동 필터.
  프론트에도 [🚫 제한 키워드 검사·삭제] 버튼(naver_check_keywords 커맨드) 제공.
- 검색 키워드는 마켓별 분리 입력: registration의 naver_keywords / coupang_keywords (없으면 keywords 공통값 폴백,
  쿠팡은 띄어쓰기 허용 searchTags 최대 20개).
- 미이식: 추천 태그 API (레거시 coudae routes/naver.js:275)
