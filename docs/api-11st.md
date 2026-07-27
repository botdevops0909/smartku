# 11번가 오픈API (셀러오피스) — 상품등록 중심 정리

- 출처: openapi.11st.co.kr 가이드 + 레거시 쿠대(routes/st11.js) 검증된 payload + DTA 실호출 결과 (2026-07-11)
- 베이스: `https://api.11st.co.kr/rest` — **https 필수** (http는 -400 "SSL을 통해서만 사용 가능")
- 인증: `openapikey` 헤더 1개. **허용 IP 등록 필수** (미등록 시 -500 "인증된 IP가 아닙니다")
- 응답: XML, 기본 EUC-KR 인코딩 (디코딩 필요)

## 상품 등록
`POST /prodservices/product` — body는 XML `<Product>` (Content-Type: text/xml;charset=euc-kr)

### 핵심 필드 (레거시 쿠대 검증 payload 기준)
| 필드 | 설명 |
|---|---|
| abrdBuyPlace | 구매지 (해외구매대행 시 D=해외) |
| selMthdCd | 판매방식 (01=고정가) |
| dispCtgrNo | 전시카테고리번호 (리프) |
| prdTypCd | 상품유형 (01=신품) |
| prdNm | 상품명 (최대 100자) |
| brand | 브랜드 |
| orgnTypCd / orgnNmVal | 원산지 유형(03=기타)/원산지명 |
| sellerPrdCd | 판매자 상품코드 (SKU) |
| prdSelQty | 판매수량 (재고) |
| prdStatCd | 01=판매중 |
| minorSelCnYn | 미성년자 구매 Y/N |
| **prdImage01** | 대표이미지 URL |
| **prdImage02~05** | 추가이미지 (총 5장까지) |
| ProductTag > tagName | 검색 태그 (반복) |
| htmlDetail | 상세 HTML (CDATA) |
| selPrc | 판매가 |
| dlvCnAreaCd / dlvWyCd | 배송가능지역(01=전국) / 배송방법(01=택배) |
| dlvCstInstBasiCd | 배송비 유형 (01=무료, 02=고정) |
| dlvCst4 | 배송비 금액 |
| bndlDlvCnYn | 묶음배송 Y/N |
| dlvCstPayTypCd | 선결제(01)/착불 |
| addrSeqOut / addrSeqIn | 출고지/반품지 주소SEQ (주소록 API로 조회) |
| rtngdDlvCst / exchDlvCst | 반품/교환 배송비 |
| ProductOption | 옵션 (colOptPrice/colValue0 등, 반복) |

### 옵션 구조 (조합형)
```xml
<ProductOption>
  <useOptYn>Y</useOptYn>
  <colTitle>옵션명</colTitle>
  <ProductOptionItem>
    <colOptPrice>추가금</colOptPrice>
    <colValue0>옵션값</colValue0>
    <colCount>재고</colCount>
    <colSellerStockCd>옵션SKU</colSellerStockCd>
  </ProductOptionItem>
</ProductOption>
```

## 연관 API
| 용도 | 엔드포인트 | 비고 |
|---|---|---|
| **전체 카테고리** | `GET /cateservice/category` | 일괄 XML ~15,000개. **IP 제한 없음** (실측) |
| 카테고리 단건 | `GET /cateservice/category/{dispNo}` | |
| 상품 단건 조회 | `GET /prodservices/product/details/{prdNo}` | 목록 API 없음 — SKU(상품번호) 단건 |
| 재고/수량 수정 | 제약 많음 — DTA는 품절/재개만 사용 | |
| 판매중지/재개 | `PUT /prodstatservice/stat/stopdisplay/{prdNo}` / `restartdisplay/{prdNo}` | |
| 주문 조회 (상태별) | `/ordservices/complete/{start}/{end}` 외 신규/발송준비 등 4종 | yyyyMMddHHmm |
| 주소록 (출고/반품지) | `/openapi/OpenApiService.tmall?method=getAddress` 계열 | addrSeq 확인용 |

## DTA 실호출 검증 기록 (2026-07-11)
- 카테고리 API: HTTP 200, 15,295개 수집 성공 (IP 제한 없음)
- 주문 API: -500 IP 미등록 (114.200.142.9 등록 필요) — 셀러오피스 > 오픈API 관리에서 등록
- DTA 구현: src-tauri/src/markets/elevenst.rs (EUC-KR 디코딩, XML flat 파싱, prdImage01~05 = 대표+추가4)
