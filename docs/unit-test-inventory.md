# DTA(스마트쿠) 단위테스트 목록 및 보강 계획

- 기준일: 2026-07-25
- 대응 명세: `docs/functional-specification.md`
- 테스트 기준선: Rust 162개(활성 156, ignored 실계정·진단 6), 본사 Worker 22개, 프런트엔드 19개
- 2026-07-25 보강: P0 18개 항목 전부 구현, P1 23개·P2 7개 구현 (Rust +70, Worker +3)
- 2026-07-27 실계정 통합 실행: 라이브 6개 전부 통과, 실제 결함 1건 발견·수정 (11절)

## 1. 분류와 실행 원칙

| 분류 | 의미 | 기본 CI |
|---|---|---|
| Unit | 순수 계산·파싱·검증·SQL 규칙, 외부 네트워크 없음 | 실행 |
| Component | 임시 SQLite/파일 또는 가짜 Worker binding 사용 | 실행 |
| Integration-live | 실제 스마트스토어·쿠팡 계정과 외부 API 사용 | `#[ignore]`, 수동 실행 |
| UI/E2E | 실제 브라우저 DOM과 Tauri IPC 연결 | Chrome 스모크 검증 도입, 전체 IPC E2E는 미구축 |

우선순위는 P0(데이터 유실·보안·금전·마켓 오등록), P1(핵심 업무 회귀), P2(보조 기능·표시)로 정의한다. 외부 HTTP는 어댑터의 요청 생성과 응답 파싱을 분리해 fixture로 검증하며, 실계정 테스트를 단위 테스트 성공의 조건으로 삼지 않는다.

## 2. 보강 전부터 있던 테스트

이 절은 2026-07-25 보강 **이전**의 테스트 목록이다. 이번에 추가한 테스트는 3~5절 표에 있다.

### 2.1 DB·부팅·동기화 (`src-tauri/src/db.rs`, `src-tauri/src/lib.rs`)

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `category_sets_upsert_by_name` | 활성 | CAT-002 |
| `schema_revision_stamped_and_guard_detects_newer_db` | 활성 | COM-002 |
| `coupang_sku_migrates_to_seller_product_id` | 활성 | MKT-009 |
| `central_categories_import_only_when_personal_tables_empty` | 활성 | CAT-005 |
| `missing_database_is_created_for_first_run` | 활성 | COM-001 |
| `remote_failure_falls_back_to_local_database` | 활성 | SYNC-002 |
| `unusable_database_path_still_opens_memory_database` | 활성 | COM-001 |
| `remote_snapshot_excludes_order_rows_and_personal_values` | 활성 | PRIV-001, COM-006 |
| `stashed_local_orders_are_restored` | 활성 | PRIV-001, SYNC-003 |
| `account_market_values_survive_partial_editor_save` | 활성 | ACC-004, MST-003 |
| `account_market_values_survive_master_editor_save` | 활성 | ACC-004, MST-003 |

### 2.2 원본·등록·가격·카테고리 규칙 (`src-tauri/src/lib.rs`)

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `failed_first_registration_creates_message_only_attempt` | 활성 | REG-004 |
| `later_failure_preserves_successful_upload_identity` | 활성 | REG-004 |
| `defaults_to_minus_for_legacy_accounts` | 활성 | ACC-005 |
| `plus_direction_adds_rate` | 활성 | ACC-005 |
| `adjustment_rounds_to_ten_won` | 활성 | ACC-005 |
| `semantic_match_prefers_context_over_exact_name` | 활성 | CAT-004 |
| `semantic_match_finds_variant_names` | 활성 | CAT-004 |
| `semantic_match_rejects_unrelated` | 활성 | CAT-004 |
| `registration_list_accepts_lines_and_commas` | 활성 | REG-002 |
| `market_profile_overrides_listing_and_credentials` | 활성 | REG-001 |
| `market_sale_price_applies_only_when_lower` | 활성 | REG-007 |
| `options_are_per_market` | 활성 | MST-003 |
| `legacy_options_copied_to_both_markets` | 활성 | MST-005 |
| `collected_options_merge_only_source_market` | 활성 | MST-005 |
| `collected_options_fill_empty_opposite_market` | 활성 | MST-005 |
| `cross_market_defaults_fill_names_prices_and_keywords` | 활성 | MST-004 |
| `market_prices_follow_master_when_unset_or_same` | 활성 | MST-004 |
| `market_prices_keep_explicit_different_value` | 활성 | MST-004 |
| `market_prices_untouched_when_master_price_same` | 활성 | MST-004 |
| `category_link_fills_only_missing_side` | 활성 | CAT-003 |
| `combos_override_derived_combinations` | 활성 | MST-005 |

### 2.3 Chrome 수집 브리지 (`src-tauri/src/browser_bridge.rs`)

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `pairing_closed_by_default` | 활성 | BRG-001 |
| `active_chrome_sources_are_validated_and_classified` | 활성 | BRG-003 |
| `source_name_cannot_spoof_an_allowed_host` | 활성 | BRG-003 |
| `option_merge_keeps_links_and_marks_missing_soldout` | 활성 | BRG-006 |
| `option_merge_prefers_source_id_and_backfills_it` | 활성 | BRG-006 |
| `agent_price_conversion_follows_default_rates` | 활성 | ACC-005 |
| `collected_product_discount_and_shipping_defaults` | 활성 | SRC-001 |
| `amazon_product_details_deserialize_separately` | 활성 | BRG-003 |
| `collected_product_confirmed_flag_gates_update` | 활성 | BRG-005 |
| `collected_sku_is_stable_for_same_source_identity` | 활성 | BRG-004 |
| `chrome_collection_message_deserializes_for_resale_path` | 활성 | BRG-007 |
| `update_mode_guards_preserve_existing_on_parse_failure` | 활성 | BRG-005 |
| `insert_preserves_unknown_stock_sentinel` | 활성 | BRG-005 |
| `open_pairing_window_opens_then_consume_closes` | 활성 | BRG-001 |
| `valid_token_hello_is_accepted_regardless_of_pairing` | 활성 | BRG-002 |
| `wrong_token_and_pair_request_rejected_when_window_closed` | 활성 | BRG-002 |
| `pair_request_accepted_only_within_open_window` | 활성 | BRG-001, BRG-002 |

### 2.4 상세 HTML·Cloudflare·본사 세션

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `clean_removes_scripts_and_attrs` | 활성 | HTML-001 |
| `clean_empty_and_junk_only` | 활성 | HTML-002 |
| `clean_zwsp_scaffold_becomes_empty` | 활성 | HTML-002 |
| `extract_srcs_unique_http_only` | 활성 | IMG-005 |
| `clean_keeps_img_without_quotes_dropped_and_no_double_wrap` | 활성 | HTML-003 |
| `d1_json_rows_skips_banner` | 활성 | SYNC-006 |
| `safe_key_strips_non_ascii` | 활성 | SYNC-008 |
| `only_https_or_debug_loopback_is_accepted` | 활성 | AUTH-001 |
| `login_status_logout_round_trip_uses_private_session_file` | 활성 | AUTH-003 |

### 2.5 스마트스토어·공통 마켓·도매매

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `sign_matches_official_vector` | 활성 | ACC-003 |
| `channel_product_reads_numeric_string_price_and_stock` | 활성 | MKT-001 |
| `channel_product_falls_back_to_original_price` | 활성 | MKT-001 |
| `register_payload_without_options_omits_option_info` | 활성 | REG-003 |
| `clean_name_strips_forbidden` | 활성 | REG-003 |
| `option_updates_extracted_defensively` | 활성 | SRC-002 |
| `supply_price_handles_fixed_and_tiered` | 활성 | SRC-001 |

### 2.6 쿠팡 어댑터 (`src-tauri/src/markets/coupang.rs`)

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `free_shipping_return_charges_follow_coupang_rule` | 활성 | REG-003 |
| `seller_product_status_maps_all_coupang_approval_stages` | 활성 | REG-006 |
| `seller_product_status_en_maps_official_status_codes` | 활성 | REG-006 |
| `seller_flow_status_prefers_korean_then_english` | 활성 | REG-006 |
| `json_i64_accepts_number_and_string` | 활성 | MKT-001 |
| `product_detail_reads_item_contents_and_deduplicates` | 활성 | MKT-002 |
| `product_detail_supports_legacy_top_level_contents` | 활성 | MKT-002 |
| `product_detail_keeps_only_varying_attributes_as_options` | 활성 | MKT-002, MST-005 |
| `upload_payload_preserves_zero_option_stock` | 활성 | REG-003 |
| `upload_payload_without_options_has_one_complete_item` | 활성 | REG-003 |
| `sale_price_reflected_in_sale_price_field` | 활성 | REG-007 |
| `overseas_flag_switches_item_fields` | 활성 | REG-003 |
| `required_documents_needs_flag_and_url` | 활성 | REG-003 |
| `display_name_uses_generated_brand_name_or_override` | 활성 | MST-003 |
| `display_name_validation_rules` | 활성 | REG-003 |
| `creds_flag_accepts_y_true_1` | 활성 | ACC-002 |
| `option_matches_attribute_ignoring_case_and_space` | 활성 | REG-003 |
| `option_falls_back_to_first_purchase_attribute` | 활성 | REG-003 |
| `grouped_attributes_emit_first_only_and_can_take_option` | 활성 | REG-003 |

### 2.7 실계정 통합 테스트

| 기존 테스트 | 상태 | 주의사항 |
|---|---|---|
| `live_register_naver` | ignored | 실제 스마트스토어 상품 생성 가능 |
| `live_stop_test_products` | ignored | 실제 판매상태 변경 가능 |
| `live_coupang_status` | ignored | 실제 쿠팡 상태 조회 |
| `live_register_coupang` | ignored | 실제 쿠팡 상품 생성 가능 |

이 네 테스트는 단위 테스트 수에 포함시키지 않고 별도 자격증명·테스트 상품 정리 절차가 있는 수동 통합 단계에서만 실행한다.

### 2.8 본사 Worker (`cloudflare/service-api/test`)

| 기존 테스트 | 상태 | 대응 요구사항 |
|---|---|---|
| `PBKDF2 password hashes verify without storing plaintext` | 활성 | COM-006 |
| `session token hashing is stable` | 활성 | AUTH-003 |
| `admin passwords and tokens use independent secure hashing` | 활성 | COM-006 |
| `customer identity normalization accepts only supported formats` | 활성 | AUTH-002 |
| `service catalog is fixed and payment states are normalized` | 활성 | AUTH-004 |
| `callback API keys use constant-time text equality helper` | 활성 | COM-006 |
| `missing PaySsam callback secrets are always rejected` | 활성 | AUTH-004 |
| `paid payment state cannot move backwards` | 활성 | AUTH-004 |
| `PaySsam bill request uses fixed amount and expected hash` | 활성 | AUTH-004 |
| `PaySsam callback rejects a paid amount mismatch and records failure` | 활성 | AUTH-004 |
| `duplicate successful PaySsam callbacks are idempotent` | 활성 | AUTH-004 |
| `release is hidden when no verified R2 object exists` | 활성 | UPD-002 |
| `release metadata is exposed only for an existing object` | 활성 | UPD-002 |
| `download streams the verified DMG with safe headers` | 활성 | UPD-002 |
| `download returns no body for HEAD requests` | 활성 | UPD-002 |
| `updater endpoint returns 204 unless channel and artifact both exist` | 활성 | UPD-001 |
| `updater endpoint exposes a signed dynamic manifest for one platform` | 활성 | UPD-001 |
| `invalid channel metadata is never exposed` | 활성 | UPD-001 |
| `updater artifact route is immutable and blocks unsafe paths` | 활성 | UPD-002 |

### 2.9 프런트엔드 이미지 편집 (`test/image-editor-utils.test.js`)

| 테스트 묶음 | 건수 | 대응 요구사항 |
|---|---:|---|
| 드래그 영역 정규화·최소 크기·캔버스 경계 | 3 | IMG-006 |
| 가운데 크기·비율 자르기 | 5 | IMG-006 |
| 상세페이지 폭 860px 비율 축소·확대 방지 | 2 | IMG-006 |
| 흰색·투명 여백 자동 감지와 no-op·오류 경계 | 5 | IMG-006 |
| 상세 이미지 배열의 지정 위치 불변 교체 | 2 | IMG-004 |
| 상세 HTML의 선택 URL 전체 교체·원문 보존 | 2 | IMG-005 |

브라우저와 Node가 동일한 `dist/image-editor-utils.js` 구현을 사용한다. Chrome 스모크 검증은 Tauri API를 최소 모의해 실제 `dist/index.html`을 로드하고, 비율 버튼 3개·힌트·크기 표시·공유 모듈과 콘솔 오류 0건을 확인했다.

## 3. P0 보강 테스트 (구현 완료)

모두 구현했다. 아래 표의 테스트 이름으로 실행·추적한다.

| 제안 ID | 대상 요구사항 | 구현된 테스트 | 확인 내용 |
|---|---|---|---|
| UT-P0-001 | PRIV-001, SYNC-003 | `remote_restore_keeps_local_orders_and_applies_remote_rows` | 원격 스냅샷 적용 후 로컬 주문 보존, 원격 비주문 데이터 반영 |
| UT-P0-002 | SYNC-002 | `remote_timeout_or_error_disables_upload_and_success_enables_it` | 제한시간·오류는 로컬 폴백 + 업로드 비활성, 성공 세션만 활성 |
| UT-P0-003 | SYNC-004 | `local_wins_only_when_supported_market_credentials_are_more` | 지원 마켓 자격증명 수 비교, 11번가 제외, 스키마 역행 차단 |
| UT-P0-004 | SYNC-005 | `edit_lease_is_read_only_only_while_another_device_holds_it` | 유효·만료·타 호스트·손상 리스 판정 (`lease_decision`) |
| UT-P0-005 | SYNC-006 | `newer_remote_generation_blocks_upload_until_received` | 원격 세대 우선 시 업로드 보류 (`upload_gate`) |
| UT-P0-006 | REC-001 | `backup_validation_rejects_unusable_files_without_touching_anything` | 손상·비스마트쿠·미래 리비전 거부, 검증은 읽기 전용 |
| UT-P0-007 | COM-006 | `settings_view_never_exposes_the_bridge_pairing_token` | UI 설정 응답에 브리지 토큰 미포함 |
| UT-P0-008 | BRG-002, BRG-003 | `only_the_exact_extension_origin_completes_the_handshake`, `handshake_accepts_only_valid_token_or_an_open_pairing_window` | Origin 정확 일치만 허용, 토큰·페어링 조합 전수, 페어링 1회 소모 |
| UT-P0-009 | REG-004 | `retry_sequence_keeps_one_row_and_never_invents_an_upload_identity` | 실패→성공→실패 시퀀스에서 식별자 불변, 계정별 1행 |
| UT-P0-010 | REG-003 | `register_preflight_rejects_each_missing_requirement_before_any_request`(naver), `payload_validator_reports_each_missing_required_field`, `payload_validator_enforces_naver_option_rules` | HTTP 전 필수값 오류, 카테고리·이미지·A/S·배송지·옵션 규칙 |
| UT-P0-011 | REG-003 | `register_preflight_rejects_each_missing_requirement_before_any_request`(coupang) | 업체코드·WING ID·썸네일·최소가·카테고리 형식 |
| UT-P0-012 | REG-007, ACC-005 | `invalid_rates_keep_base_price_and_result_never_goes_below_ten_won`, `sale_price_boundaries_never_produce_an_invalid_discount` | 잘못된 조정률 무시, 음수·오버플로 없음, 할인가 경계 |
| UT-P0-013 | MST-003, MST-005 | `saving_one_market_profile_never_touches_the_other_market` | 한 마켓 저장이 반대 마켓 이름·가격·카테고리·옵션을 바꾸지 않음 |
| UT-P0-014 | MKT-008, BRG-005 | `collected_update_applies_only_valid_fields_and_keeps_user_edits`, `collected_update_fills_an_empty_detail_html` | 유효 필드만 반영, 사용자 상세·마켓 프로필 보존 |
| UT-P0-015 | AUTH-001, AUTH-003 | `plain_http_remote_addresses_are_always_rejected`, `session_is_saved_privately_or_reported_as_failed`, `public_status_reports_configuration_and_session_state` | 평문 HTTP 거부, 0600 권한, 저장 실패를 성공으로 보고하지 않음 |
| UT-P0-016 | AUTH-004 | `PaySsam callbacks with a wrong or missing key never touch payment rows`, `a paid payment never regresses on later failed or cancelled callbacks`, `a mismatched callback is recorded as failed and only a correct amount can settle it` | 위조 키·미설정·미존재 결제건 거부, 상태 역행 없음, 한 번만 확정 |
| UT-P0-017 | AST-003 | `preview_never_changes_data_and_only_apply_updates`, `apply_without_a_search_term_is_refused`, `invalid_batch_arguments_are_rejected_before_any_update`, `applied_batch_commands_write_the_expected_values` | 미리보기 DB 무변경, 검색어 없는 apply 차단, 인자 검증, 적용 결과 |
| UT-P0-018 | AST-001, AST-005, AST-007 | `only_whitelisted_actions_and_commands_are_dispatched` | 화이트리스트 밖 액션·명령 거부, SET 절에 등록·삭제 구문 없음 |

## 4. P1 보강 테스트

### 4.1 구현 완료

| 제안 ID | 대상 요구사항 | 구현된 테스트 | 확인 내용 |
|---|---|---|---|
| UT-P1-001 | ACC-001, ACC-006 | `account_rows_join_their_business_and_delete_cleans_up` | 사업자 조인 조회, 삭제 시 계정·주문·업로드 연쇄 정리 |
| UT-P1-002 | ORD-001 | `order_collection_is_deduplicated_per_account_and_order_no` | 중복 수집 무시, 계정별 별개 행, UNIQUE 제약 |
| UT-P1-003 | ORD-003, ORD-004 | `order_actions_follow_the_market_support_table` | 쿠팡 미지원 액션 WING 안내, 미정의 액션 거부, 송장 필수 |
| UT-P1-005 | SET-001 | `revenue_history_rows_match_the_fixture_and_stay_unique`, `revenue_history_handles_empty_and_malformed_payloads` | 주문×아이템 전개, 수수료 합산, 식별자 유일, 빈 응답 안전 |
| UT-P1-006 | INQ-001 | `inquiries_deduplicate_and_only_successful_answers_are_recorded` | 문의 중복 없음, 실패는 답변완료로 기록하지 않음 |
| UT-P1-013 | MST-002 | `deleting_a_master_removes_only_its_own_links` | 선택 원본만 삭제, 다른 원본·계정 보존 |
| UT-P1-014 | MST-004 | `only_empty_market_values_receive_the_shared_default`, `shared_price_and_keywords_follow_the_same_rule` | 조합 전수에서 사용자값 불변, 가격·키워드 전파 대칭 |
| UT-P1-018 | IMG-003 | `public_object_keys_are_ascii_safe_and_keep_the_extension` | 안전 키 정규화, 경로 탈출 차단, 동일 입력 동일 키 |
| UT-P1-019 | HTML-001 | `sanitizer_removes_every_executable_element_and_attribute`, `sanitizer_preserves_legitimate_content_around_attacks`, `sanitizer_handles_malformed_and_nested_payloads`, `only_safe_image_sources_survive` | 공격 corpus 20종, 정상 콘텐츠 보존, 깨진 HTML 수렴, 위험 스킴 차단 |
| UT-P1-020 | SRC-002 | `option_extraction_never_invents_values_from_broken_payloads`, `missing_api_key_is_reported_without_calling_the_api` | 파싱 실패 시 값 미생성, 중복 제거, 상한 준수, 키 없음 즉시 안내 |
| UT-P1-021 | CAT-001 | `category_sync_upserts_by_market_and_code` | (마켓, 코드) upsert 멱등, 타 마켓 불변 |
| UT-P1-022 | CAT-003 | `category_links_are_unique_per_pair_and_keep_partial_values` | UNIQUE 쌍 규칙, 부분 연결 보존, 지정 쌍만 삭제 |
| UT-P1-024 | AI-003, AI-004 | `ai_input_limits_are_eight_images_and_two_thousand_chars`, `broken_ai_responses_yield_no_object`, `the_response_object_is_picked_from_noisy_output` | 8개·2,000자 상한, 잘못된 JSON에서 값 미생성 |
| UT-P1-025 | REC-002 | `repair_restores_only_broken_json_cells`, `repair_skips_when_almost_every_cell_looks_broken` | 손상 셀만 복구, 정상값 불변, 대량 판정 시 보류 |
| UT-P1-026 | COM-003 | `unsupported_markets_are_rejected_by_every_dispatch` | 11개 디스패치 전부 명시 오류, 상태 변경 없음 |
| UT-P1-028 | COM-005 | `only_https_approved_domains_open_as_official_links`, `source_links_allow_only_http_schemes` | 허용 도메인·위장 도메인 차단, 위험 스킴 거부 |
| UT-P1-029 | MKT-003 | `market_product_updates_touch_only_the_target_row` | 대상 행만 변경, 계정 삭제 시 해당 상품만 정리 |
| UT-P1-034 | AI-006 | `model_and_effort_settings_are_passed_through` | 모델·effort 인자 전달, 미설정 시 기본값 위임 |
| UT-P1-035 | SYNC-007 | `d1_row_parsing_rejects_non_json_output` | 배너·오류 출력에서 세대를 지어내지 않음 |
| UT-P1-037 | AST-004 | `renaming_an_option_backfills_the_source_link_only_once`, `option_stock_and_price_change_only_matching_combinations`, `a_missing_option_value_changes_nothing` | 연결값 최초 1회 백필, 대상 조합만 변경 |
| UT-P1-038 | AST-005 | `market_actions_target_only_deployed_products` | 배포 상품만 대상, 미지원 마켓·미배포 제외 |
| UT-P1-039 | AST-008 | `created_at_is_filled_by_trigger_and_backfilled_deterministically` | 트리거 자동 기록, 날짜 소스 기반 결정론적·멱등 백필 |
| UT-P1-040 | AST-002 | `assistant_queries_aggregate_orders_and_recent_products` | 기간·상태별 집계, `products-recent` 경계와 미배포 판정 |

### 4.2 미구현 — 테스트 경계 도입이 선행돼야 함

아래 항목은 대상 코드가 `reqwest` 직접 호출 또는 Tauri `State`/`AppHandle`에 묶여 있어
앱 런타임 없이 요청·응답을 가로챌 수 없다. 7절 1·2번(HTTP trait 경계, 동기화 상태 머신 분리)을
먼저 적용해야 결정적으로 검증할 수 있다.

| 제안 ID | 대상 요구사항 | 막힌 이유 |
|---|---|---|
| UT-P1-004 | ORD-005 | 상태 적용이 HTTP 성공 이후 커맨드 안에서 갱신된다 |
| UT-P1-007~009 | MKT-001, MKT-002, PERF-001~002 | 페이지네이션·상세 배치가 `reqwest` 루프 내부에 있어 호출 수 계측 불가 |
| UT-P1-010~012 | MKT-005~007 | push·비교·삭제 dispatch가 실제 API 응답에 의존 |
| UT-P1-015, UT-P1-016 | REG-001, REG-005 | 미리보기·수정 커맨드가 `State<AppState>`를 요구 |
| UT-P1-017 | IMG-001 | 이미지 입력 검증이 앱 데이터 폴더 IO와 결합 |
| UT-P1-023 | CAT-005 | 시드 적용 자체는 `central_categories_import_only_when_personal_tables_empty`로 커버, 로그인 지연·손상 시드 경로는 미커버 |
| UT-P1-027, UT-P1-030~033, UT-P1-036 | COM-004, MKT-004, MST-001, ORD-006, AI-002, SYNC-009 | 커맨드 단위 실행 경로가 앱 상태에 의존 |

## 5. P2 및 UI/E2E 보강 테스트

### 5.1 구현 완료

| 제안 ID | 대상 요구사항 | 구현된 테스트 | 확인 내용 |
|---|---|---|---|
| UT-P2-001 | IMG-002 | `image_tags_upsert_by_name_and_disappear_on_delete` | 파일명 기준 upsert, 태그 검색, 삭제 후 잔여 없음 |
| UT-P2-002 | HTML-004 | `detail_frames_upsert_per_scope_and_reference` | (범위, 참조ID)별 1행, 타 범위 불변 |
| UT-P2-003 | KEY-001 | `seller_tags_are_normalized_deduplicated_and_capped` | 공백 제거·중복 제외·10개 상한·순서 안정 |
| UT-P2-006 | SYNC-008 | `one_key_per_day_and_retention_covers_only_days_eight_to_fifteen` | 하루 1키, 8~15일 구간만 삭제, 월·연·윤년 경계 |
| UT-P2-008 | ORD-002 | `order_filters_intersect_and_sort_as_expected` | 사업자·계정·상태 교집합, 정렬, 빈 결과 |
| UT-P2-010 | SYNC-001 | `remote_mode_requires_complete_credentials`, `d1_database_name_falls_back_to_the_default` | 미설정 시 원격 비활성, wrangler 모드 구분 |
| UT-P2-011 | AST-006 | `create_product_requires_a_name_and_clamps_negative_numbers` | 이름 필수, 음수 가격·재고 0 보정, SKU 유일성 |

### 5.2 미구현

| 제안 ID | 대상 요구사항 | 막힌 이유 |
|---|---|---|
| UT-P2-004 | CAT-006 | 카테고리 정책·원산지 응답 변환이 API 응답 수신 경로 안에 있다 |
| UT-P2-005 | AI-005 | 로그 sink가 전역 `OnceLock`이라 이벤트 순서 검증에 앱 초기화가 필요하다 |
| UT-P2-007 | REC-003 | 원격 액션 수신 루프가 커맨드 밖 백그라운드 태스크에 있다 |
| UT-P2-009 | AI-001 | Codex 설치·로그인 상태 판정이 외부 프로세스 실행에 의존한다 |
| UT-P2-012 | AST-007 | 액션 키 화이트리스트는 UT-P0-018로 커버, 설정 `cmd`의 숫자 형식 검증은 커맨드 경로 안에 남아 있다 |

### 5.3 UI/E2E (미구축)

E2E-001~009는 실제 WebView와 Tauri IPC 연결이 필요해 이번 범위에 포함하지 않았다.
Chrome 스모크 검증(실제 `dist/index.html` 로드 + 모의 `__TAURI__`)만 유지한다.

| 제안 ID | 대상 요구사항 | 종류 | 기대 결과 |
|---|---|---|---|
| E2E-001 | ACC-001 | UI/E2E | 사업자 추가→계정 추가→연결 상태 렌더링 |
| E2E-002 | MKT-001, MKT-002 | UI/E2E | 목록 수집 후 선택 상세 보강, 진행·오류·재시도 표시 |
| E2E-003 | MST-003 | UI/E2E | 원본 편집 스마트스토어↔쿠팡 전환 왕복 시 값 보존 |
| E2E-004 | REG-001, REG-002 | UI/E2E | 미리보기→계정 선택→등록 확인, 이중 클릭 중복 요청 방지 |
| E2E-005 | IMG-004 | UI/E2E | 대표·추가·상세 이미지 교체·정렬 후 재조회 동일 |
| E2E-006 | BRG-001 | UI/E2E | 페어링 창 열기·만료·성공 상태가 UI와 브리지에서 일치 |
| E2E-007 | SYNC-005 | UI/E2E | 타 컴퓨터 편집 리스 수신 시 쓰기 버튼 비활성 및 안내 |
| E2E-008 | REC-001 | UI/E2E | 백업 미리보기→확인→복원→화면 재조회 흐름 |
| E2E-009 | AST-003, AST-005 | UI/E2E | 비서 채팅에서 batch 제안→미리보기 카드→확인 버튼→적용·화면 갱신 |

## 6. 자원 사용 검증

| 제안 ID | 대상 요구사항 | 계측 | 합격 조건 |
|---|---|---|---|
| PERF-T01 | PERF-001, PERF-003 | 가짜 상품 API 호출 카운터 | N개 목록 수집 시 상세 호출 0, 페이지 호출은 필요한 수만큼 |
| PERF-T02 | PERF-002 | 상세 API 카운터 | 선택 수 또는 배치 상한보다 호출 수가 많지 않음 |
| PERF-T03 | PERF-003 | 중복 페이지 fixture | 같은 SKU 상세를 한 실행에서 두 번 요청하지 않음 |
| PERF-T04 | PERF-004 | timeout·429·500 fixture | 제한시간 내 종료, 성공 건 보존, 재시도 상한 준수 |
| PERF-T05 | PERF-005 | R2/D1 가짜 클라이언트 | 변경 없는 100 tick에서 PUT 0, 세대 불변이면 GET 0 |
| PERF-T06 | PERF-006 | AI 입력·큐 부하 | 첨부/문자/동시성 상한 준수, 종료 후 임시파일과 자식 프로세스 없음 |

## 7. 권장 테스트 가능성 개선

1. `reqwest::Client` 직접 호출을 마켓별 HTTP trait 또는 로컬 mock server 경계로 감싸 요청 URL·헤더·body와 오류를 결정적으로 검증한다.
2. `run()` 안의 원격 동기화 루프를 `SyncDecision` 순수 상태 머신과 I/O 실행기로 분리해 세대 충돌·리스·폴백을 단위 테스트한다.
3. `dist/index.html`의 이미지 자르기·리사이즈·교체 계산은 `dist/image-editor-utils.js`로 분리해 Node 테스트를 도입했다. 남은 DOM 이벤트·Tauri IPC 저장 흐름은 WebView E2E로 보강한다.
4. 테스트 DB 경로는 테스트명+난수의 독립 임시 디렉터리를 사용해 병렬 실행 충돌을 막는다.
5. API 응답 fixture는 개인정보와 실제 키를 제거하고 공급자 API 버전·수집일을 파일명 또는 메타데이터에 기록한다.
6. property test를 가격 경계, 옵션 조합, 카테고리 연결, HTML sanitizer에 우선 적용한다.

## 8. 실행 명령과 완료 기준

```text
npm run check:frontend
cargo test --manifest-path src-tauri/Cargo.toml --lib
cargo check --manifest-path src-tauri/Cargo.toml
cd cloudflare/service-api && npm test && npm run check
```

완료 판정:

- 기본 자동 테스트는 외부 자격증명 없이 재현 가능해야 한다.
- ignored 실계정 테스트는 기본 실행에서 네트워크나 상품 변경을 일으키지 않아야 한다.
- P0 테스트 실패 시 배포를 차단한다.
- 새 요구사항은 최소 하나의 정상·경계·실패 케이스와 연결한다.
- 테스트명, 요구사항 ID, 구현 변경이 함께 추적되지 않으면 완료로 보지 않는다.

## 9. 나머지 요구사항 추적 테스트

| 제안 ID | 대상 요구사항 | 종류 | 기대 결과 |
|---|---|---|---|
| UT-P1-026 | COM-003 | Unit | 미지원 마켓·액션이 `지원하지 않는 마켓` 등 명시 오류를 반환하고 상태를 바꾸지 않음 |
| UT-P1-027 | COM-004 | Component | 필수 ID·값 누락, SQL·HTTP 부분 실패가 구분된 오류와 건별 성공/실패 수로 반환됨 |
| UT-P1-028 | COM-005 | Unit | `http`/`https`와 정상 미리보기만 허용하고 위험 스킴·실행 HTML은 차단됨 |
| UT-P1-029 | MKT-003 | Component | 상품 CRUD·이동·재고 수정 후 대상 행만 정확히 변경되고 재조회 결과가 동일함 |
| UT-P1-030 | MKT-004 | Component | 단건·일괄 원본 가져오기가 중복 원본/연결을 만들지 않고 출처를 보존함 |
| UT-P1-031 | MST-001 | Component | 원본 전체 필드 저장→조회 왕복에서 이미지 순서·마켓 프로필·옵션·출처가 보존됨 |
| UT-P2-008 | ORD-002 | Component | 사업자·계정·상태 필터의 교집합과 빈 결과, 정렬·페이지 결과가 정확함 |
| UT-P1-032 | ORD-006 | Unit | 반품·취소 조회와 택배사/쿠팡 취소 보조 dispatch가 마켓·필수값 규칙을 지킴 |
| UT-P2-009 | AI-001 | Component | Codex 없음·로그아웃·로그인 상태와 설정 보조 결과가 정확하며 오류가 구조화됨 |
| UT-P1-033 | AI-002 | Component | 각 AI 명령이 올바른 작업 유형·입력 파일을 전달하고 취소/실패 시 데이터를 바꾸지 않음 |
| UT-P1-034 | AI-006 | Component | 모델·effort 설정이 전달되고 동시 실행·입력 큐 상한을 초과하지 않음 |
| UT-P2-010 | SYNC-001 | Unit | Cloudflare 설정이 없으면 원격 client 생성·외부 호출 0회이고 로컬 모드로 시작함 |
| UT-P1-035 | SYNC-007 | Unit | D1 오류 시 60초보다 잦은 전체 GET이 없고 HEAD/hash 변경 때만 다운로드함 |
| UT-P1-036 | SYNC-009 | Component | DB·이미지 최초 이전이 모두 성공한 뒤에만 완료 플래그가 저장되고 실패 시 재시도 가능함 |

## 10. 검증 결과 (2026-07-25 보강 실행)

### 10.1 실행 결과

- `npm run check:frontend`: **19 passed, 0 failed**, 공유 모듈 문법 검사 통과.
- `cargo test --manifest-path src-tauri/Cargo.toml --lib`: **154 passed, 0 failed, 4 ignored** (보강 전 84 → +70).
- `cargo check --manifest-path src-tauri/Cargo.toml`: **통과**. 기존 경고 8건(폐기 예정 API·미사용 코드)은 그대로다.
- `cd cloudflare/service-api && npm test`: **22 passed, 0 failed** (보강 전 19 → +3).
- `cd cloudflare/service-api && npm run check`: **통과**.
- 자동 테스트 합계: 기본 실행 **195 passed, 0 failed**, 수동 실계정 **4 ignored**.

### 10.2 보강 중 발견해 고친 결함

| 결함 | 영향 | 조치 |
|---|---|---|
| `detail_html::clean`이 `javascript:`·`vbscript:`·`blob:` 등 실행 가능한 이미지 `src`를 그대로 통과시켰다 (`data:`만 차단) | 상세페이지·미리보기에 위험 스킴이 남아 COM-005·HTML-001 위반 | `safe_img_src`를 도입해 http(s)·상대 경로만 허용하고 나머지는 이미지째 제거 |
| 닫히지 않은 태그가 섞인 상세를 반복 정리하면 `<div>` 래퍼가 매번 한 겹씩 늘어났다 | 수집 중 잘린 상세에서 정리 버튼을 누를 때마다 HTML이 커짐 | 미완결 태그 조각 제거 + `<div>` 균형 보정으로 고정점 수렴 |
| `restore_db_backup`이 이 앱보다 새 스키마의 백업도 복원했다 | 스키마 역행으로 데이터 손실 가능 | `validate_backup_source`에서 미래 리비전 백업을 거부 |

### 10.3 테스트를 위해 분리한 순수 함수

커맨드 본문에 인라인으로 있던 판정 로직을 I/O 없는 함수로 떼어내고 호출부를 교체했다 (동작 동일).

`lease_decision` · `boot_apply_decision` · `count_market_credentials` · `upload_gate` ·
`validate_backup_source` · `app_settings_view` · `save_upload_success_in_db` ·
`origin_allowed` · `handshake_decision` · `UPDATE_COLLECTED_SQL` ·
`naver::preflight_register` · `coupang::preflight_register` · `coupang::parse_revenue_entries` ·
`batch_set_sql` · `apply_option_batch` · `setup_action` ·
`approved_external_url` · `allowed_source_url` · `daily_backup_key` · `expired_backup_keys` ·
`detail_html::safe_img_src` · `ai::limit_detail_text`

기존 테스트 중 커맨드 SQL을 복사해 검증하던 `update_mode_guards_preserve_existing_on_parse_failure`와
브리지 handshake 테스트 3개는 실제 코드(상수·함수)를 직접 호출하도록 바꿨다 —
복사본이 실제 구현과 어긋나 있던 상태(상세 HTML 가드 조건)를 이번에 확인했다.

### 10.4 커버리지

- 명세의 기능 요구사항은 **100개**(고유 ID 기준)이고, 자동 테스트가 직접 연결된 범위는 **81개**다
  (보강 전 49개 → +32). 이전 판의 "106개"는 ID가 아닌 항목 수를 센 값이라 100개로 바로잡았다.
- 남은 19개: `CAT-006`, `COM-004`, `IMG-001`, `MKT-004`~`MKT-007`, `MST-001`, `ORD-005`, `ORD-006`,
  `REC-003`, `REG-005`, `SYNC-009`, `PERF-001`~`PERF-006`.
- P0 제안 18개는 **전부 구현**했다. P1은 23개, P2는 7개를 구현했다.
- 남은 항목(4.2·5.2·5.3절)은 HTTP 경계·앱 런타임 의존 때문이며, 7절 1·2번 개선이 선행 조건이다.
- ignored 4개는 실제 마켓 계정에서 상품 생성·상태 변경 가능성이 있어 기본 실행에서 제외한다.

## 11. 실계정 통합 테스트 (2026-07-27 실행)

실제 스마트스토어·쿠팡 계정으로 `#[ignore]` 라이브 테스트를 실행했다.
`cargo test --lib live_ -- --ignored --nocapture --test-threads=1` 로 6개 전부 통과하며,
실행 후 마켓에 테스트 상품이 남지 않는다.

### 11.1 실행한 시나리오

| 테스트 | 결과 |
|---|---|
| `live_register_naver` | 등록 성공 → 검색 인덱스 반영 대기 후 삭제까지 확인 |
| `live_register_coupang` | 등록 성공(승인요청됨) → 재시도 끝에 삭제 확인 |
| `live_coupang_status` | `sellerProductId` 상태 조회, 승인완료/승인반려/삭제됨 판별 확인 |
| `live_stop_test_products` | 미정리 목록 일괄 정리 |
| `live_diagnose_naver_origin_resolution` | 채널상품번호 → 원상품 해석 진단 |
| `live_diagnose_naver_search_raw` | 상품 검색 응답 원문 진단 |

### 11.2 발견해 고친 결함 — 엉뚱한 상품 조작 (P0급)

**증상.** 라이브 등록 직후 자동 판매중지를 걸었더니, 매번 새로 등록한 상품이 아니라
**항상 같은 다른 상품**(가장 최근 등록분)이 판매중지됐다.

**원인.** 네이버 상품 검색 API가 `channelProductNos` 필터를 **무시하고 계정 전체 목록을
최신순으로** 반환하는 경우가 있는데, `naver::resolve_origin_no`가 응답의 **첫 결과를
검증 없이** 채택했다. 진단 테스트로 확인한 실제 응답:

```
[channelProductNos 검색] 요청 [13684744276] → 결과 10건
  originProductNo=13624558042 channelProductNos=[13684744276]   ← 요청한 상품
  originProductNo=13624550519 channelProductNos=[13684736644]   ← 첫 결과로 뽑히던 다른 상품
  ... (계정 전체가 최신순으로)
```

**영향.** `set_selling`(판매중지·재개), `push_stock`, `push_price`, `delete_product`,
`product_status`가 모두 이 해석을 쓴다. 즉 재고·가격·판매상태 반영과 삭제가
**의도한 상품이 아닌 최근 등록 상품에 적용될 수 있었다.**

**조치.** 요청한 식별자를 실제로 가진 항목만 채택하도록 고쳤다.

- `pick_origin_by_number`: 응답의 `channelProducts[].channelProductNo`에 요청 번호가
  실제로 들어 있는 항목만 인정하고, 없으면 원상품번호 직접 매칭을 시도한다.
- `pick_origin_by_seller_code`: 관리코드가 응답에 실려 오면 정확히 일치할 때만,
  비어 오면 결과가 1건일 때만 인정한다.
- 어느 쪽도 못 찾으면 **아무 상품도 건드리지 않고 오류**를 낸다.

회귀 테스트: `origin_resolution_never_picks_an_unrelated_product`,
`seller_code_resolution_requires_an_exact_match` (실제 응답 형태를 fixture로 사용).

쿠팡은 `external-vendor-sku-codes/{sku}` 경로 파라미터 방식이라 같은 문제가 없다.

### 11.3 라이브 테스트 자체의 개선

| 문제 | 조치 |
|---|---|
| 등록 테스트가 실판매 가능한 상품을 남기고, 정리는 사람이 환경변수로 따로 실행해야 했다 | 등록 확인 후 `cleanup_now`가 삭제(실패 시 판매중지)까지 수행 |
| 네이버는 등록 직후 몇 초간 검색 인덱스에 없어 정리가 실패했다 | 4초 간격 5회 재시도 (수정 전에는 이 구간에서 엉뚱한 상품을 지웠을 수 있다) |
| 쿠팡은 승인 심사 중 삭제·판매중지가 모두 API로 막혀 그 자리에서 정리 불가 | 미정리 상품을 `src-tauri/live-test-pending.txt`에 기록하고 `live_stop_test_products`가 나중에 일괄 정리 |
| 환경변수 없이 전체 실행하면 진단 테스트가 실패했다 | 미지정 시 안내 후 건너뛰기 |

### 11.4 남은 개선 제안

앱은 등록 후 채널상품번호만 저장하고, 이후 조작 때마다 검색으로 원상품번호를 재해석한다.
등록 응답의 `originProductNo`를 함께 저장하면 검색 해석 자체가 불필요해져
이 계열의 오조작 위험이 근본적으로 사라진다 (`master_uploads.item_code` 활용 가능).
