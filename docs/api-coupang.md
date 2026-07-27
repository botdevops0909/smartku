# 쿠팡 OPENAPI — 상품등록 중심 정리

- 출처: developers.coupangcorp.com (2026-07-11 수집, 공식 "상품 생성" 문서 전문 기반)
- 인증: HMAC-SHA256 (CEA). `Authorization: CEA algorithm=HmacSHA256, access-key=.., signed-date=yyMMdd'T'HHmmss'Z', signature=..`
- message = signed_date + method + path + query (query는 '?' 없이)
- 허용 IP 등록 필수 (WING > 판매자정보 > OPEN API 키 발급)

## 상품 생성
`POST /v2/providers/seller_api/apis/api/v1/marketplace/seller-products`

### 최상위 필수 필드
| 필드 | 타입 | 설명 |
|---|---|---|
| sellerProductName | String | 등록상품명 (발주서용, 최대 100자) |
| vendorId | String | 업체코드 (A로 시작) |
| saleStartedAt / saleEndedAt | String | `yyyy-MM-dd'T'HH:mm:ss` (종료 2099년까지) |
| deliveryMethod | String | SEQUENCIAL(일반)/COLD_FRESH(신선냉동)/MAKE_ORDER(주문제작)/**AGENT_BUY(구매대행)**/VENDOR_DIRECT(설치·직접) |
| deliveryCompanyCode | String | 택배사 코드 (예: CJGLS) |
| deliveryChargeType | String | FREE/NOT_FREE/CHARGE_RECEIVED(착불)/CONDITIONAL_FREE |
| deliveryCharge | Number | 기본배송비 (유료/조건부) |
| freeShipOverAmount | Number | 조건부 무료 기준금액 (100원 단위, 무료면 0) |
| deliveryChargeOnReturn | Number | 초도반품배송비 (무료배송 시 소비자 부담분) |
| remoteAreaDeliverable | String | Y/N 도서산간 |
| unionDeliveryType | String | UNION_DELIVERY/NOT_UNION_DELIVERY (묶음은 출고지 필수) |
| returnCenterCode 외 반품지 6종 | String | returnChargeName/companyContactNumber/returnZipCode/returnAddress/returnAddressDetail/returnCharge |
| outboundShippingPlaceCode | Number | 출고지 코드 — **AGENT_BUY는 해외주소지만 가능** |
| vendorUserId | String | WING 로그인 ID |
| requested | Boolean | true=자동 승인요청 |
| items | List | 옵션목록 (최대 200개) |

### 선택 필드
displayCategoryCode(미입력 시 카테고리 자동매칭), displayProductName, brand, brandId,
generalProductName, productGroup, requiredDocuments(구비서류), extraInfoMessage 등

### items[] 필드
| 필드 | 설명 |
|---|---|
| itemName | 옵션명, 아이템 간 중복 금지, 최대 150자 |
| originalPrice / salePrice | 할인기준가 / 판매가 (동일하면 '쿠팡가' 노출) |
| maximumBuyCount | 재고 (최대 99999) |
| maximumBuyForPerson / ...Period | 인당 구매제한 (0/1 = 무제한) |
| outboundShippingTimeDay | 기준출고일 (당일=1) |
| unitCount | 단위수량 (단가 표시용, 단일상품=1) |
| adultOnly | ADULT_ONLY/EVERYONE |
| taxType | TAX/FREE |
| parallelImported | PARALLEL_IMPORTED/NOT_PARALLEL_IMPORTED (병행수입은 수입신고필증 URL 필요) |
| overseasPurchased | OVERSEAS_PURCHASED/NOT_OVERSEAS_PURCHASED (구매대행은 인보이스영수증 URL 필요) |
| pccNeeded | 구매대행이면 반드시 true (개인통관부호 수집) |
| externalVendorSku | 판매자상품코드 (발주서 응답에 포함) |
| barcode / emptyBarcode / emptyBarcodeReason | 바코드 (없으면 empty=true+사유) |
| certifications | 인증정보 (카테고리 메타 기반) |
| searchTags | 검색태그 |
| images | imageOrder(0=대표), imageType(REPRESENTATION/DETAIL), vendorPath(URL) — **대표1 + 기타 9 = 총 10장** |
| notices | 고시정보 (카테고리 메타의 필수 항목 채움) |
| attributes | 구매옵션(exposed=EXPOSED)/검색옵션 — 카테고리 메타 필수 속성 |
| contents | 상세페이지 (contentsType TEXT + contentDetails) |

## 연관 API (DTA 구현에서 사용)
| 용도 | 엔드포인트 |
|---|---|
| 카테고리 자동추천 | `POST .../v2/product/categorization/predict` |
| 카테고리 메타(고시/속성) | `GET .../v1/marketplace/meta/category-related-metas/display-category-codes/{code}` |
| 카테고리 트리(1뎁스씩) | `GET .../v1/marketplace/meta/display-categories/{code}` |
| 출고지 조회 | `GET /v2/providers/marketplace_openapi/apis/api/v1/vendor/shipping-place/outbound` |
| 반품지 조회 | `GET /v2/providers/openapi/apis/api/v4/vendors/{vendorId}/returnShippingCenters` (pageSize 최대 50) |
| 상품 목록 페이징 | `GET .../v1/marketplace/seller-products` |
| 재고 변경 | `PUT .../v1/marketplace/vendor-items/{id}/quantities/{qty}` |
| 판매중지/재개 | `PUT .../v1/marketplace/vendor-items/{id}/sales/stop|resume` |
| 발주서(주문) 조회 | 분단위 timeFrame + 페이징 |

## DTA 구현 메모 (src-tauri/src/markets/coupang.rs)
- register_product(): 카테고리 자동추천→메타 조회→notices/attributes 자동 구성, 출고지/반품지 자동 조회
- 해외구매대행: creds overseas_purchase=Y → AGENT_BUY + pccNeeded + invoice_url 구비서류, 출고일 기본 15
- 이미지: 대표(imageOrder 0, REPRESENTATION) + additional_images 9장(DETAIL) = 10장
- category_policy(): 카테고리 메타의 노출(구매)옵션 규칙을 option_rules로 반환 — name/dataType/basicUnit/usableUnits/required.
  프론트(dist/index.html)는 카테고리가 정해지면 이 규칙으로 쿠팡 옵션 그룹을 자동 세팅한다
  (NUMBER 필수옵션 → "1"+기본단위 자동 입력(예: 1개), STRING 필수옵션 → 그룹 생성 + "본품" 기본값, 규칙 힌트 표시).
- 카테고리 연쇄 자동설정: 상품명 → categorization/predict → find_category_link로 네이버 카테고리까지 자동.
  원본상품 툴바 [🎯 카테고리·옵션 자동설정]이 카테고리/옵션 빈 상품 전체에 일괄 적용.
