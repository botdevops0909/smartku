(() => {
  if (globalThis.__smartCoupangCollectorLoaded) return;
  globalThis.__smartCoupangCollectorLoaded = true;

  const SITE_NAMES = [
    [/coupang\.com$/, "쿠팡"], [/shopping\.naver\.com$/, "네이버 쇼핑"],
    [/smartstore\.naver\.com$/, "스마트스토어"], [/amazon\./, "Amazon"],
    [/aliexpress\.com$/, "AliExpress"], [/temu\.com$/, "Temu"],
    [/taobao\.com$/, "타오바오"], [/1688\.com$/, "1688"], [/gmarket\.co\.kr$/, "G마켓"],
    [/auction\.co\.kr$/, "옥션"], [/11st\.co\.kr$/, "11번가"], [/lotteon\.com$/, "롯데ON"],
    [/interpark\.com$/, "인터파크"], [/domeggook\.com$/, "도매꾹"],
    [/oliveyoung\.co\.kr$/, "올리브영"], [/amoremall\.com$/, "아모레퍼시픽몰"]
  ];
  const text = (value) => String(value || "").replace(/\s+/g, " ").trim();
  const absolute = (value) => { try { return new URL(value, location.href).href; } catch (_) { return ""; } };
  const unique = (items) => [...new Set(items.filter(Boolean))];
  // 확장자가 없어도 이미지일 수 있으므로(쿠팡/아마존 CDN), 명백한 비이미지 리소스만 배제한다.
  const NON_IMAGE_URL = /\.(?:js|css|svg|woff2?|ttf|eot|ico|json|mp4|webm|m3u8|pdf)(?:[?#]|$)/i;

  // P4: 통화 결정 — 명시 통화(offer/meta) 우선, 다음 호스트(타오바오·1688은 ¥=위안),
  // 다음 가격 문자열 기호, 최후에 KRW. ¥는 중국/일본 공용이라 호스트 판별이 먼저다.
  function detectCurrency(explicit, priceText) {
    const e = text(explicit).toUpperCase();
    if (/^[A-Z]{3}$/.test(e)) return e;
    const host = location.hostname;
    const s = String(priceText || "");
    if (/₩|원|KRW/i.test(s)) return "KRW";
    if (/taobao\.com|tmall\.com|1688\.com/.test(host)) return "CNY";
    if (/amazon\.co\.jp|rakuten\.co\.jp|yahoo\.co\.jp/.test(host)) return "JPY";
    if (/US\$|USD|\$/.test(s)) return "USD";
    if (/€|EUR/i.test(s)) return "EUR";
    if (/£|GBP/i.test(s)) return "GBP";
    if (/元|CNY|RMB/i.test(s)) return "CNY";
    if (/¥|JPY|円/i.test(s)) return "JPY";
    // 가격 문자열을 못 얻어도(변형 선택 전 buybox 미노출 등) 해외 마켓 호스트면 그 통화로.
    // 통화를 놓치면 원화 리셀로 오분류되어 구매대행 환산·원가 보존이 통째로 빠진다.
    if (/(^|\.)amazon\.com$/.test(host)) return "USD";
    if (/(^|\.)amazon\.co\.uk$/.test(host)) return "GBP";
    if (/(^|\.)amazon\.(de|fr|it|es|nl)$/.test(host)) return "EUR";
    if (/(^|\.)aliexpress\./.test(host)) return "USD";
    return "KRW";
  }

  function normalizedImageUrl(value) {
    // 빈/공백 입력은 그대로 빈 값으로 — new URL("", href)가 페이지 URL로 둔갑해 대표이미지를 오염시키는 것을 막는다.
    if (!value || !String(value).trim()) return "";
    try {
      const url = new URL(String(value).trim(), location.href);
      if (url.pathname.includes("/_next/image") && url.searchParams.get("url")) {
        return new URL(url.searchParams.get("url"), location.href).href;
      }
      // 문서 자체(html/php 등)나 페이지 경로는 이미지가 아니므로 배제
      if (/\.(?:html?|php|aspx?|jsp)(?:[?#]|$)/i.test(url.pathname)) return "";
      return url.href;
    } catch (_) { return ""; }
  }

  function walk(value, visit, path = [], seen = new WeakSet(), depth = 0) {
    if (!value || typeof value !== "object" || depth > 12 || seen.has(value)) return;
    seen.add(value);
    visit(value, path);
    if (Array.isArray(value)) {
      value.slice(0, 500).forEach((child, index) => walk(child, visit, path.concat(String(index)), seen, depth + 1));
    } else {
      Object.entries(value).slice(0, 500).forEach(([key, child]) => walk(child, visit, path.concat(key), seen, depth + 1));
    }
  }

  function jsonObjectAt(textValue, start) {
    const open = textValue.indexOf("{", start);
    if (open < 0) return null;
    let depth = 0, quoted = false, escaped = false;
    for (let i = open; i < textValue.length; i += 1) {
      const ch = textValue[i];
      if (quoted) {
        if (escaped) escaped = false;
        else if (ch === "\\") escaped = true;
        else if (ch === '"') quoted = false;
        continue;
      }
      if (ch === '"') quoted = true;
      else if (ch === "{") depth += 1;
      else if (ch === "}" && --depth === 0) {
        try { return JSON.parse(textValue.slice(open, i + 1)); } catch (_) { return null; }
      }
    }
    return null;
  }

  const STATE_GLOBALS = [
    "__PRELOADED_STATE__", "__NEXT_DATA__", "__APOLLO_STATE__",
    "__INITIAL_STATE__", "__NUXT__", "__REDUX_STATE__", "__STORE__",
    "runParams", // AliExpress 구형/신형 상품 상태 (skuModule·imageModule)
    "g_page_config", "__INIT_DATA__" // 타오바오/1688 상품 상태
  ];
  function embeddedStates() {
    const states = [];
    // SPA(스마트스토어·쿠팡 등)는 상품 데이터를 window 전역 객체에 담는다 — 이미 파싱된 객체를 직접 읽는 게
    // <script> 텍스트를 정규식으로 자르는 것보다 안정적이다. 이걸 놓쳐 이미지·옵션·상세가 통째로 누락됐다.
    STATE_GLOBALS.forEach((key) => {
      try {
        const value = window[key];
        if (value && typeof value === "object") states.push(value);
      } catch (_) {}
    });
    document.querySelectorAll('script[type="application/json"], script[type="application/ld+json"], script:not([src])').forEach((script) => {
      const body = script.textContent || "";
      if (!body.trim()) return;
      if (script.type === "application/json" || script.type === "application/ld+json") {
        try { states.push(JSON.parse(body)); } catch (_) {}
      }
      STATE_GLOBALS.forEach((marker) => {
        const pos = body.indexOf(marker);
        if (pos >= 0) {
          const parsed = jsonObjectAt(body, pos + marker.length);
          if (parsed) states.push(parsed);
        }
      });
    });
    return states;
  }

  function rawImageUrls() {
    const html = document.documentElement.innerHTML;
    const decoded = html
      .replace(/\\u002F/gi, "/")
      .replace(/\\\//g, "/")
      .replace(/&amp;/g, "&");
    const matches = decoded.match(/https?:\/\/[^"'<>\s]+?(?:\.jpe?g|\.png|\.webp)(?:\?[^"'<>\s]*)?/gi) || [];
    // 네이버(pstatic/naver) + 쿠팡(coupangcdn) + 아마존(media-amazon) + 알리(alicdn) + 일반 이미지 CDN.
    return unique(matches.map(absolute).filter((url) =>
      /(?:pstatic\.net|naver\.net|naver\.com|coupangcdn\.com|coupang\.com|media-amazon\.com|images-amazon\.com|alicdn\.com|aliexpress-media\.com|cloudfront\.net|akamaized\.net|image[0-9]*\.|img[0-9]*\.|cdn[.-])/i.test(url)));
  }

  async function networkProductStates() {
    const productId = location.pathname.match(/\/products\/(\d+)/)?.[1] || "";
    const directUrls = productId ? [
      new URL(`/i/v1/products/${productId}`, location.origin).href,
      new URL(`/n/v2/products/${productId}`, location.origin).href
    ] : [];
    const urls = unique(directUrls.concat(performance.getEntriesByType("resource")
      .map((entry) => entry.name)
      .filter((url) => {
        try {
          const parsed = new URL(url);
          return parsed.origin === location.origin &&
            /product|option|detail|catalog|channel/i.test(parsed.pathname + parsed.search) &&
            !/\.(?:js|css|png|jpe?g|gif|webp|svg|woff2?)(?:\?|$)/i.test(parsed.pathname);
        } catch (_) { return false; }
      })))
      .slice(0, 24);
    const states = [];
    // P5: 각 fetch에 4초 AbortController 타임아웃 — 한 엔드포인트가 스톨해도 수집이 무한 대기하지 않는다.
    await Promise.all(urls.map(async (url) => {
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 4000);
      try {
        const response = await fetch(url, { credentials: "include", cache: "force-cache", signal: controller.signal });
        const type = response.headers.get("content-type") || "";
        if (!response.ok || !/json/i.test(type)) return;
        states.push(await response.json());
      } catch (_) {} finally { clearTimeout(timer); }
    }));
    return states;
  }

  function imageUrl(node) {
    if (!node) return "";
    const candidates = [
      node.getAttribute("data-src"), node.getAttribute("data-original"),
      node.getAttribute("data-lazy-src"), node.currentSrc, node.getAttribute("src")
    ];
    const value = candidates.find((candidate) => candidate && !/^(data:|blob:)/i.test(candidate));
    return value ? normalizedImageUrl(value) : "";
  }

  function imagesFrom(root) {
    if (!root) return [];
    const urls = [...root.querySelectorAll("img")].map(imageUrl);
    root.querySelectorAll("source[srcset], img[srcset]").forEach((node) => {
      String(node.getAttribute("srcset") || "").split(",").forEach((part) => urls.push(absolute(part.trim().split(/\s+/)[0])));
    });
    return unique(urls);
  }

  function representativeFromStates(states) {
    let result = "";
    states.forEach((state) => walk(state, (node, path) => {
      if (result || Array.isArray(node)) return;
      Object.entries(node).forEach(([key, value]) => {
        if (result || typeof value !== "string") return;
        const fullKey = `${path.join(".")}.${key}`;
        if (/representativeImage(?:Url)?(?:\.url)?$|representativeImage.*\.url$/i.test(fullKey)) {
          result = normalizedImageUrl(value);
        }
      });
    }));
    return result;
  }

  function visualMainImage() {
    const candidates = [...document.querySelectorAll("img")].map((node, index) => {
      const url = imageUrl(node);
      if (!url) return null;
      const rect = node.getBoundingClientRect();
      const width = node.naturalWidth || rect.width || 0;
      const height = node.naturalHeight || rect.height || 0;
      const top = rect.top + window.scrollY;
      let score = Math.min(width * height, 2_000_000);
      if (top < 1400) score += 1_000_000;
      if (width >= 300 && height >= 300) score += 800_000;
      if (/shop-phinf|shopping-phinf|pstatic\.net/i.test(url)) score += 400_000;
      if (/logo|icon|banner|profile/i.test(`${node.alt || ""} ${node.className || ""} ${url}`)) score -= 1_500_000;
      return { url, score: score - index };
    }).filter(Boolean).sort((a, b) => b.score - a.score);
    return candidates[0]?.url || "";
  }

  function siteName() {
    const host = location.hostname.replace(/^www\./, "");
    const found = SITE_NAMES.find(([pattern]) => pattern.test(host));
    return found ? found[1] : host;
  }

  function jsonLdProduct() {
    const nodes = [];
    document.querySelectorAll('script[type="application/ld+json"]').forEach((script) => {
      try {
        const value = JSON.parse(script.textContent);
        const add = (v) => {
          if (Array.isArray(v)) v.forEach(add);
          else if (v && typeof v === "object") { nodes.push(v); if (v["@graph"]) add(v["@graph"]); }
        };
        add(value);
      } catch (_) {}
    });
    return nodes.find((node) => {
      const type = node["@type"];
      return type === "Product" || (Array.isArray(type) && type.includes("Product"));
    }) || {};
  }

  function firstText(selectors) {
    for (const selector of selectors) {
      const node = document.querySelector(selector);
      const value = node && (node.content || node.value || node.textContent);
      if (text(value)) return text(value);
    }
    return "";
  }

  // 가격 문자열 → 정수. P2: "10,000~50,000"은 숫자를 이어붙이지 않고 첫(하한) 금액만.
  // P3: 로캘 판별 — 마지막 구분자가 소수점인지 천단위인지 뒤 자릿수로 추정.
  function parseOnePrice(token) {
    let s = String(token).trim();
    if (!s) return NaN;
    const lastComma = s.lastIndexOf(",");
    const lastDot = s.lastIndexOf(".");
    const lastSep = Math.max(lastComma, lastDot);
    if (lastSep >= 0) {
      const decimals = s.length - lastSep - 1;
      const sepChar = s[lastSep];
      // 마지막 구분자 뒤가 1~2자리면 소수점, 3자리면 천단위로 본다.
      if (decimals === 3) {
        // 천단위 구분자 → 모든 구분자 제거
        s = s.replace(/[.,]/g, "");
      } else {
        // 소수점 → 그 앞의 다른 구분자는 천단위로 제거, 마지막 구분자는 '.'로
        s = s.slice(0, lastSep).replace(/[.,]/g, "") + "." + s.slice(lastSep + 1);
      }
    }
    const n = Number.parseFloat(s);
    return Number.isFinite(n) ? n : NaN;
  }
  function parsePrice(value) {
    const raw = String(value || "");
    // 숫자 토큰(구분자 포함)들만 추출 — "10,000원 ~ 50,000원" → ["10,000","50,000"]
    const tokens = raw.match(/\d[\d.,]*/g);
    if (!tokens || !tokens.length) return 0;
    for (const tk of tokens) {
      const n = parseOnePrice(tk);
      if (Number.isFinite(n) && n > 0) return Math.round(n); // 범위면 하한(첫 유효값) 채택
    }
    return 0;
  }


  function amazonVariationCombos(states, groups) {
    if (!/(^|\.)amazon\./i.test(location.hostname) || !groups.length) return [];
    const variationMaps = [];
    const addMap = (value) => {
      if (!value || Array.isArray(value) || typeof value !== "object") return;
      if (Object.entries(value).some(([asin, values]) => /^[A-Z0-9]{10}$/i.test(asin) && Array.isArray(values))) {
        variationMaps.push(value);
      }
    };
    states.forEach((state) => walk(state, (node) => {
      if (!Array.isArray(node)) addMap(node.dimensionValuesDisplayData);
    }));
    document.querySelectorAll("script:not([src])").forEach((script) => {
      const body = script.textContent || "";
      let pos = body.indexOf("dimensionValuesDisplayData");
      while (pos >= 0) {
        addMap(jsonObjectAt(body, pos + "dimensionValuesDisplayData".length));
        pos = body.indexOf("dimensionValuesDisplayData", pos + 1);
      }
    });

    const normalizedGroups = groups.map((group) => (group.items || []).map((item) => text(item.value).toLowerCase()));
    const orderByGroup = (rawValues) => {
      if (!Array.isArray(rawValues) || rawValues.length !== groups.length) return null;
      const ordered = new Array(groups.length);
      const used = new Set();
      for (const raw of rawValues) {
        const value = text(raw);
        const index = normalizedGroups.findIndex((items, groupIndex) => !used.has(groupIndex) && items.includes(value.toLowerCase()));
        if (index < 0) return null;
        used.add(index);
        ordered[index] = value;
      }
      return ordered.every(Boolean) ? ordered : null;
    };
    const combos = [];
    const seenAsins = new Set();
    variationMaps.forEach((map) => Object.entries(map).forEach(([rawAsin, rawValues]) => {
      const asin = text(rawAsin).toUpperCase();
      const values = orderByGroup(rawValues);
      if (!values || seenAsins.has(asin)) return;
      seenAsins.add(asin);
      combos.push({ values, sku: asin, price: 0, stock: -1 });
    }));
    if (combos.length) return combos.slice(0, 200);

    if (groups.length === 1) {
      return (groups[0].items || []).flatMap((item) => {
        const asin = text(item.source_id).toUpperCase();
        return /^[A-Z0-9]{10}$/.test(asin)
          ? [{ values: [item.value], sku: asin, price: Number(item.price) || 0, stock: Number.isFinite(Number(item.stock)) ? Number(item.stock) : -1 }]
          : [];
      }).slice(0, 200);
    }
    return [];
  }

  function extractOptions(states = []) {
    const groups = [];
    document.querySelectorAll("select").forEach((select, index) => {
      if (groups.length >= 3 || select.disabled) return;
      // 검색 필터·정렬·카테고리·수량 셀렉트는 구매 옵션이 아니다(쿠팡 searchCategories, Amazon #quantity 등).
      if (/categor|filter|sort|search|page|quantity|qty/i.test(String(select.className) + " " + select.id + " " + (select.name || ""))) return;
      // 숨겨진 셀렉트(비디오 설정·자막 등 위젯 내부)는 제외.
      if (select.offsetParent === null) return;
      const items = [...select.options]
        .map((option) => ({ value: text(option.textContent), raw: text(option.value) }))
        .filter((entry) => entry.value && !/선택|option|select/i.test(entry.value) && entry.value !== "전체")
        .slice(0, 60)
        .map(({ value, raw }) => {
          const item = { value, price: 0, stock: 0, image: "" };
          // option의 value 속성이 표시 텍스트와 다른 별도 코드면 소스 옵션 ID로 보존 —
          // 재수집 시 옵션명이 바뀌어도 이 ID로 정확히 매핑한다(가격·재고 동기화 유지).
          if (raw && raw !== value && raw.length <= 60 && !/선택/.test(raw)) item.source_id = raw;
          return item;
        });
      if (items.length) {
        const label = select.labels && select.labels[0] ? text(select.labels[0].textContent) : "옵션 " + (index + 1);
        groups.push({ title: label || "옵션 " + (index + 1), items });
      }
    });

    // 11번가 등 커스텀 드롭다운 옵션(select 없음): li.option_item 안의 .option_name 텍스트를 옵션 값으로 수집.
    if (!groups.length) {
      const values = unique([...document.querySelectorAll('li[class*="option_item"] [class*="option_name"], ul[class*="option"] li [class*="option_name"]')]
        .map((node) => text(node.textContent))
        .filter((value) => value && value.length <= 120 && !/선택하세요|선택해 주세요/.test(value)))
        .slice(0, 100);
      if (values.length) groups.push({ title: "옵션", items: values.map((value) => ({ value, price: 0, stock: 0, image: "" })) });
    }

    // G마켓/옥션 커스텀 셀렉트(.uxeselectbox): ul 안의 li 텍스트가 옵션 값("에져민트(480ml) - 423개 남음").
    // 옵션 영역(goods_option/item_option_area) 안의 것만 채택 — 리뷰/문의 폼의 셀렉트("제목" 등)를 배제한다.
    if (!groups.length) {
      // 옥션은 실제 옵션 박스가 옵션 영역 밖(구매 사이드바)에 렌더되므로 scope로 못박지 않는다.
      // 대신 리뷰/문의/게시판 영역 안의 셀렉트("제목" 등)만 조상 검사로 배제하고, 숨겨진 잔재 박스보다 보이는 박스를 우선한다.
      const seenSignatures = new Set();
      const isReviewArea = (el) => !!el.closest('[class*="review" i], [class*="board" i], [class*="qna" i], [class*="claim" i], form');
      const allBoxes = [...document.querySelectorAll('[class*="uxeselectbox"]')].filter((box) => !isReviewArea(box));
      const visibleBoxes = allBoxes.filter((box) => box.offsetParent !== null);
      // 보이는 옵션 박스가 하나라도 있으면 숨겨진 잔재 박스(옥션 essential_op "test" 등)는 버린다.
      const boxes = (visibleBoxes.length ? visibleBoxes : allBoxes).slice(0, 6);
      boxes.forEach((box, index) => {
        if (groups.length >= 3) return;
        const values = unique([...box.querySelectorAll("ul li")].map((node) => text(node.textContent))
          .filter((value) => value && value.length <= 120 && !/선택하세요|옵션선택|선택해 주세요/.test(value))).slice(0, 100);
        if (!values.length) return;
        const signature = values.join("|");
        if (seenSignatures.has(signature)) return;
        seenSignatures.add(signature);
        const label = text(box.querySelector('button, [class*="select-item_option"]')?.textContent).replace(/열기$/, "").trim();
        groups.push({
          title: (label || "옵션 " + (index + 1)).slice(0, 60),
          items: values.map((value) => {
            const stockMatch = value.match(/-\s*([0-9,]+)개\s*남음/);
            return { value: value.replace(/\s*-\s*[0-9,]+개\s*남음.*$/, ""), price: 0, stock: stockMatch ? parsePrice(stockMatch[1]) : -1, image: "" };
          })
        });
      });
    }

    // 롯데ON(.optionWrap): ul li 텍스트가 "엠버 브라운12,870" 형태, 품절은 li.disabled + "[품절]" 접두.
    if (!groups.length) {
      const wrap = document.querySelector('.optionWrap, [class*="productOptionContent"]');
      if (wrap) {
        const label = text(wrap.querySelector('.resultTitle, [class*="resultTitle"]')?.textContent) || "옵션";
        const items = [];
        wrap.querySelectorAll("ul li").forEach((node) => {
          if (items.length >= 100) return;
          let raw = text(node.textContent).replace(/재입고 알림.*$/, "").replace(/^\[품절\]\s*/, "");
          const soldOut = /disabled/.test(String(node.className)) || /\[품절\]|품절$/.test(text(node.textContent));
          raw = raw.replace(/품절$/, "").trim();
          // 끝의 가격 숫자(콤마 포함) 분리 — "엠버 브라운12,870" → 값 "엠버 브라운", 가격 12870
          const priceMatch = raw.match(/([0-9][0-9,]{2,9})$/);
          const value = priceMatch ? raw.slice(0, raw.length - priceMatch[1].length).trim() : raw;
          if (!value || value.length > 120 || items.some((entry) => entry.value === value)) return;
          items.push({ value, price: priceMatch ? parsePrice(priceMatch[1]) : 0, stock: soldOut ? 0 : -1, image: "" });
        });
        if (items.length) groups.push({ title: label.slice(0, 60), items });
      }
    }

    // Amazon 인라인 트위스터: #inline-twister-row-{dim} 안의 li들이 변형 옵션(크기·색상 등).
    if (!groups.length) {
      const rows = [...document.querySelectorAll('[id^="inline-twister-row-"]')].slice(0, 3);
      rows.forEach((row, index) => {
        const rawTitle = text(row.querySelector('[id^="inline-twister-dim-title-"]')?.textContent);
        const title = (rawTitle.split(":")[0] || "옵션 " + (index + 1)).trim();
        const items = [];
        row.querySelectorAll("li").forEach((node) => {
          if (items.length >= 100) return;
          const img = node.querySelector("img");
          // 색상 스와치는 li 텍스트가 CSS 잔재라 img.alt가 정답. 텍스트 옵션은 swatch 타이틀 사용.
          const value = text(img?.alt) || text(node.querySelector(".swatch-title-text, .swatch-title-text-display, .a-size-base")?.textContent);
          if (!value || value.length > 120 || /^\/\*/.test(value) || items.some((entry) => entry.value === value)) return;
          // 스와치는 64px 소형(_SS64_) — 갤러리처럼 사이즈 토큰을 제거해 원본 크기 URL로 저장한다.
          const swatch = img ? absolute(img.getAttribute("src") || "") : "";
          const item = { value, price: 0, stock: -1, image: swatch.replace(/\._[^./]+_\./, ".") };
          // 변형별 ASIN을 원본 연결 ID로 남기고, 아래 조합 생성에서 우리 SKU로도 사용한다.
          const directAsin = text(node.getAttribute("data-asin") || node.getAttribute("data-defaultasin") || node.getAttribute("data-csa-c-item-id") || "").replace(/^amzn1\.asin\./i, "");
          const hrefAsin = text((node.querySelector('a[href*="/dp/"], a[href*="/gp/product/"]')?.href || "").match(/\/(?:dp|gp\/product)\/([A-Z0-9]{10})(?:[/?]|$)/i)?.[1]);
          const idAsin = text(String(node.id || "").match(/([A-Z0-9]{10})/i)?.[1]);
          const asin = (directAsin.match(/^[A-Z0-9]{10}$/i) ? directAsin : hrefAsin || idAsin).toUpperCase();
          if (asin) item.source_id = asin;
          items.push(item);
        });
        if (items.length) groups.push({ title: title.slice(0, 60), items });
      });
    }

    // AliExpress SKU 위젯: sku-item--wrap 안에 title("용량: 600ML")과 값 박스들이 있다.
    if (!groups.length) {
      const wraps = [...document.querySelectorAll('[class*="sku-item--wrap"]')].slice(0, 3);
      wraps.forEach((wrap, index) => {
        const rawTitle = text(wrap.querySelector('[class*="sku-item--title"]')?.textContent);
        const title = (rawTitle.split(":")[0] || "옵션 " + (index + 1)).trim();
        const items = [];
        wrap.querySelectorAll('[class*="sku-item--text"], [class*="sku-item--image"] img, [class*="sku-item--selected"]').forEach((node) => {
          if (items.length >= 100) return;
          const value = node.tagName === "IMG" ? text(node.alt) : text(node.textContent);
          if (!value || value.length > 120 || items.some((entry) => entry.value === value)) return;
          items.push({ value, price: 0, stock: -1, image: node.tagName === "IMG" ? absolute(node.getAttribute("src") || "") : "" });
        });
        if (items.length) groups.push({ title: title.slice(0, 60), items });
      });
    }

    // 타오바오/1688 SKU 위젯: sku-prop/SkuContent 블록 안에 그룹명과 값 목록이 있다.
    if (!groups.length) {
      const wraps = [...document.querySelectorAll('[class*="sku-prop" i], [class*="SkuContent" i], [class*="skuItem" i]')].slice(0, 3);
      wraps.forEach((wrap, index) => {
        const rawTitle = text(wrap.querySelector('[class*="sku-title" i], [class*="ItemLabel" i], dt')?.textContent);
        const title = (rawTitle.split(/[:：]/)[0] || "옵션 " + (index + 1)).trim();
        const items = [];
        wrap.querySelectorAll('li, [class*="valueItem" i], [class*="sku-item" i]').forEach((node) => {
          if (items.length >= 100) return;
          const img = node.querySelector("img");
          const value = text(img?.alt) || text(node.textContent);
          if (!value || value.length > 120 || items.some((entry) => entry.value === value)) return;
          items.push({ value, price: 0, stock: -1, image: img ? absolute(img.getAttribute("src") || "") : "" });
        });
        if (items.length) groups.push({ title: title.slice(0, 60), items });
      });
    }

    // 쿠팡 신형 옵션 피커(.option-picker-container): li마다 옵션명·가격·이미지가 DOM에 있고 select는 없다.
    if (!groups.length) {
      const picker = document.querySelector('.option-picker-container, [class*="option-picker"]');
      if (picker) {
        const axisTitle = text(picker.querySelector('[class*="option-picker-select"] [class*="flex-1"] > div:first-child')?.textContent) || "옵션";
        const items = [];
        picker.querySelectorAll("li").forEach((node) => {
          if (items.length >= 100) return;
          const value = text(node.querySelector('[class*="font-bold"], strong, b')?.textContent || node.textContent.split("\n")[0]).slice(0, 120);
          if (!value || items.some((entry) => entry.value === value)) return;
          const price = parsePrice(node.querySelector('[class*="price"]')?.textContent || "");
          const soldOut = /일시품절|품절|재입고/.test(node.textContent);
          items.push({ value, price, stock: soldOut ? 0 : -1, image: absolute(node.querySelector("img")?.getAttribute("src") || "") });
        });
        if (items.length) groups.push({ title: axisTitle.slice(0, 60), items });
      }
    }

    const byTitle = new Map(groups.map((group) => [group.title, group]));
    const add = (titleValue, optionValue, item = {}) => {
      const title = text(titleValue || "옵션");
      const value = text(optionValue);
      if (!value || value.length > 120 || /선택하세요|선택해 주세요/.test(value)) return;
      if (!byTitle.has(title)) {
        const group = { title, items: [] };
        byTitle.set(title, group);
        groups.push(group);
      }
      const group = byTitle.get(title);
      if (!group.items.some((entry) => entry.value === value)) {
        group.items.push({
          value,
          price: parsePrice(item.additionalPrice || item.optionPrice || item.price || 0),
          stock: Number(item.stockQuantity || item.optionStock || item.stock || 0) || 0,
          image: absolute(item.imageUrl || item.optionImageUrl || item.image || "")
        });
      }
    };
    states.forEach((state) => walk(state, (node, path) => {
      if (Array.isArray(node)) return;
      for (let index = 1; index <= 3; index += 1) {
        const pairValue = node[`optionValue${index}`] || node[`optionValueName${index}`];
        if (pairValue) {
          // optionName{i}=그룹명, optionValue{i}=값 (일반형)
          add(node[`optionName${index}`] || node[`optionGroupName${index}`], pairValue, node);
        } else if (typeof node[`optionName${index}`] === "string" && node[`optionName${index}`].trim()) {
          // 스마트스토어 optionCombinations: optionName{i} 자체가 조합 값. 그룹명 보강, 없으면 "옵션N".
          var groupName = node[`optionCombinationGroupName${index}`] || node[`optionGroupName${index}`] || ("옵션" + index);
          add(groupName, node[`optionName${index}`], node);
        }
      }
      const joinedPath = path.join(".").toLowerCase();
      if (joinedPath.includes("option")) {
        add(node.optionGroupName || node.groupName || node.optionName, node.optionValueName || node.optionValue || node.valueName, node);
        if (Array.isArray(node.values)) {
          node.values.forEach((value) => add(node.name || node.optionName || node.groupName, value.name || value.value || value.text, value));
        }
      }
    }));
    groups.forEach((group) => { group.items = group.items.slice(0, 100); });
    const combos = amazonVariationCombos(states, groups);
    return combos.length ? { groups, combos } : { groups };
  }

  function extractKeywords(ld, states, title) {
    const values = [];
    // 영문 제목의 공백 분리 조각('Up','to','with' 등)이 키워드로 저장되던 문제 —
    // 순수 영문 토큰은 3자 이상 + 불용어 제외를 요구한다 (한글은 2자면 유효한 단어가 많아 그대로).
    const EN_STOP = /^(?:the|and|for|with|from|this|that|are|was|you|your|our|per|via|off|out|not|but|its|has|have|had|can|will|all|any|one|two|new|use|of|in|on|by|at|or|to|up|an|a|is|it|as|be|de|la|le|el|und|mit|für)$/i;
    const add = (input) => {
      if (Array.isArray(input)) return input.forEach(add);
      if (input && typeof input === "object") return Object.values(input).forEach(add);
      String(input || "").split(/[,#|]/).forEach((part) => {
        const keyword = text(part).replace(/[<>"']/g, "").slice(0, 30);
        if (keyword.length < 2 || keyword.length > 30 || /^https?:/i.test(keyword) || values.includes(keyword)) return;
        if (/^[\x20-\x7e]+$/.test(keyword) && (keyword.length < 3 || EN_STOP.test(keyword) || /^[\d\W]+$/.test(keyword))) return;
        values.push(keyword);
      });
    };
    add(ld.keywords);
    add(document.querySelector('meta[name="keywords"]')?.content);
    states.forEach((state) => walk(state, (node, path) => {
      if (Array.isArray(node)) return;
      Object.entries(node).forEach(([key, value]) => {
        const fullKey = `${path.join(".")}.${key}`;
        if (/keyword|searchTag|tagList|tags$/i.test(fullKey)) add(value);
      });
    }));
    String(title || "").split(/[\s/()[\]{}·,+_-]+/).forEach(add);
    return values.slice(0, 20);
  }

  function cleanDetail(source) {
    const copy = typeof source === "string"
      ? new DOMParser().parseFromString(source, "text/html").body
      : source.cloneNode(true);
    copy.querySelectorAll("script, style, noscript, iframe, form, button, nav, header, footer").forEach((node) => node.remove());
    copy.querySelectorAll("*").forEach((node) => {
      [...node.attributes].forEach((attribute) => {
        if (/^on/i.test(attribute.name) || attribute.name === "srcset") node.removeAttribute(attribute.name);
        if ((attribute.name === "src" || attribute.name === "href") && attribute.value) node.setAttribute(attribute.name, absolute(attribute.value));
      });
      if (node.tagName === "IMG") {
        const src = imageUrl(node);
        if (src) node.setAttribute("src", src);
      }
    });
    return copy.innerHTML.slice(0, 300000);
  }

  function detailData(states = []) {
    const selectors = [
      "#INTRODUCE", "#productDetail", "#product-detail", "#product-information",
      ".se-main-container", ".product-detail-content", ".c_product_view_content", "#tabpanelDetail1",
      ".detailLayout", ".product-detail", ".productDetail", "[data-testid*='detail']",
      // Amazon A+ 콘텐츠·상품 설명, AliExpress 설명 컨테이너
      "#aplus_feature_div", "#aplus", "#productDescription_feature_div", "#productDescription",
      '[class*="description--wrap"]', "#product-description",
      // 타오바오/1688 상세 컨테이너
      "#J_DivItemDesc", '[class*="content-detail"]', "#detailContentContainer", '[class*="desc-root"]'
    ];
    // P6: 추천/연관/함께 본 상품 캐러셀은 상세로 쓰지 않는다(이미지가 더 많아도 제외).
    const isRecommendation = (el) => /recommend|related|similar|cross[-_]?sell|reco|함께|추천|연관|자주\s*구매/i
      .test((el.id || "") + " " + (typeof el.className === "string" ? el.className : ""));
    const roots = selectors
      .map((selector) => document.querySelector(selector))
      .filter(Boolean)
      .filter((el) => !isRecommendation(el));
    document.querySelectorAll("iframe").forEach((frame) => {
      try {
        const doc = frame.contentDocument;
        const root = doc && (selectors.map((selector) => doc.querySelector(selector)).find(Boolean) || doc.body);
        if (root && imagesFrom(root).length) roots.push(root);
      } catch (_) {}
    });
    let embedded = "";
    states.forEach((state) => walk(state, (node) => {
      if (Array.isArray(node)) return;
      ["detailContent", "productDetail", "detailHtml", "descriptionHtml"].forEach((key) => {
        if (typeof node[key] === "string" && node[key].length > embedded.length && /<(?:img|p|div|table)\b/i.test(node[key])) embedded = node[key];
      });
    }));
    // 셀렉터는 구체성 순이므로, 이미지를 가진 가장 구체적인 상세 컨테이너를 우선한다(최다 정렬 아님).
    const root = roots.find((el) => imagesFrom(el).length) || roots[0];
    const sourceHtml = embedded.length > (root ? root.innerHTML.length : 0) ? cleanDetail(embedded) : (root ? cleanDetail(root) : "");
    const parsed = new DOMParser().parseFromString(sourceHtml, "text/html");
    const images = imagesFrom(parsed.body);
    const html = images.length ? '<div data-smart-coupang-detail="images-only">' + images
      .map((url) => '<img src="' + url.replace(/"/g, "%22") + '" style="display:block;max-width:100%;height:auto;margin:0 auto" />')
      .join("") + "</div>" : "";
    return { html, images };
  }


  function amazonProductDetails() {
    if (!/(^|\.)amazon\./i.test(location.hostname)) return {};
    const clean = (value, max = 4000) => text(value).replace(/\s+/g, " ").slice(0, max);
    const uniqueTexts = (selectors, limit, maxEach = 1000) => {
      const values = [];
      document.querySelectorAll(selectors).forEach((node) => {
        const value = clean(node.textContent, maxEach);
        if (value && !values.some((saved) => saved.toLowerCase() === value.toLowerCase())) values.push(value);
      });
      return values.slice(0, limit);
    };
    const specs = [];
    document.querySelectorAll([
      "#productOverview_feature_div tr",
      "#productDetails_techSpec_section_1 tr",
      "#productDetails_techSpec_section_2 tr",
      "#productDetails_detailBullets_sections1 tr",
      "#productDetails_detailBullets_sections2 tr"
    ].join(",")).forEach((row) => {
      const cells = row.querySelectorAll("th, td");
      if (cells.length < 2) return;
      const label = clean(cells[0].textContent, 200);
      const value = clean(cells[cells.length - 1].textContent, 1000);
      if (label && value && !specs.some((item) => item.label === label && item.value === value)) specs.push({ label, value });
    });
    const bullets = uniqueTexts("#feature-bullets li .a-list-item, #feature-bullets li", 20, 1500)
      .filter((value) => !/make sure this fits|see more product details/i.test(value));
    const detailBullets = uniqueTexts("#detailBullets_feature_div li, #detailBulletsWrapper_feature_div li", 30, 1500);
    const description = clean(document.querySelector("#productDescription")?.textContent, 8000);
    const important = uniqueTexts("#important-information .a-section, #legalDisclaimer_feature_div, #safetyInformation_feature_div", 10, 2500);
    const aplus = clean(document.querySelector("#aplus_feature_div, #aplus")?.textContent, 12000);
    const result = { bullets, description, specs: specs.slice(0, 60), detail_bullets: detailBullets, important, aplus };
    return Object.fromEntries(Object.entries(result).filter(([, value]) => Array.isArray(value) ? value.length : Boolean(value)));
  }

  // 상세가 이미지로만 된 페이지(중국 사이트 등)에서 제목·옵션·상세를 이미지에서 뽑도록,
  // 앱의 AI 비전이 읽을 후보 이미지를 페이지 순서대로 수집한다. 텍스트 상세/옵션이 충분하면 건너뛴다.
  function imageOcrPlan(details, options, title) {
    const detailTextLen = (details.html || "").replace(/<[^>]*>/g, "").replace(/\s+/g, "").length;
    const optionItems = (options.groups || []).reduce((sum, g) => sum + g.items.length, 0);
    // 상세 텍스트가 빈약(200자 미만)하거나 옵션이 이미지로만 있을 때 이미지 추출을 권한다.
    const detailIsImageOnly = detailTextLen < 200 && (details.images || []).length > 0;
    const optionsThin = optionItems === 0;
    // 페이지의 큰 이미지를 위→아래 순서로 모은다(상세 이미지 우선, 없으면 본문 큰 이미지).
    const ordered = [];
    const push = (u) => { if (u && !ordered.includes(u)) ordered.push(u); };
    (details.images || []).forEach(push);
    if (ordered.length < 3) {
      [...document.querySelectorAll("img")]
        .filter((n) => (n.naturalWidth || n.width || 0) >= 300 && (n.naturalHeight || n.height || 0) >= 200)
        .sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top)
        .forEach((n) => push(imageUrl(n)));
    }
    const targets = ordered.filter(Boolean).slice(0, 40);
    const wanted = [];
    if (!title) wanted.push("title");
    if (optionsThin) wanted.push("options");
    if (detailIsImageOnly) wanted.push("detail");
    return {
      image_only: detailIsImageOnly,
      needs_extraction: wanted.length > 0 && targets.length > 0,
      extract: wanted,            // 이미지에서 뽑을 항목: title·options·detail
      ocr_images: targets,        // AI 비전이 읽을 이미지 (페이지 순서)
    };
  }

  // 앱의 코덱스(AI)가 최대한 파싱하도록 페이지 원본 HTML을 정제해 보낸다.
  // 스크립트·스타일·SVG·주석·불필요 속성을 제거해 토큰을 아끼고, 상세/본문 영역을 우선한다.
  function cleanHtmlForCodex() {
    const pick = document.querySelector(
      "#dpx-aplus-product-description_feature_div, #aplus, #productDescription, #detail, #detailArea, .detail_area, [class*='detail'], [id*='detail'], main, #root, body"
    ) || document.body;
    if (!pick) return "";
    const clone = pick.cloneNode(true);
    clone.querySelectorAll("script, style, noscript, svg, link, iframe, template").forEach((n) => n.remove());
    // 요소 속성 정리: class/id/href/src/alt/title/데이터 속성 등 파싱에 쓸모 있는 것만 유지.
    const KEEP = new Set(["href", "src", "alt", "title", "id", "class", "data-src", "value", "colspan", "rowspan"]);
    clone.querySelectorAll("*").forEach((el) => {
      [...el.attributes].forEach((attr) => {
        if (!KEEP.has(attr.name.toLowerCase())) el.removeAttribute(attr.name);
      });
    });
    let html = clone.innerHTML
      .replace(/<!--[\s\S]*?-->/g, "")
      .replace(/\s{2,}/g, " ")
      .replace(/(\n\s*){2,}/g, "\n")
      .trim();
    // 코덱스 입력 상한 — 240KB로 자른다(대부분의 상세는 그 안에 든다).
    if (html.length > 240000) html = html.slice(0, 240000);
    return html;
  }

  function collect(extraStates = []) {
    const ld = jsonLdProduct();
    const states = embeddedStates().concat(extraStates);
    const offer = Array.isArray(ld.offers) ? ld.offers[0] || {} : ld.offers || {};
    let stateProduct = {};
    let stateScore = -1;
    states.forEach((state) => walk(state, (node) => {
      if (Array.isArray(node)) return;
      const keys = Object.keys(node);
      const score = (keys.some((key) => /productName|productTitle/i.test(key)) ? 3 : 0) +
        (keys.some((key) => /salePrice|discountedPrice/i.test(key)) ? 2 : 0) +
        (keys.some((key) => /representativeImage|productImages/i.test(key)) ? 2 : 0) +
        (keys.some((key) => /optionInfo|optionCombination/i.test(key)) ? 1 : 0);
      if (score > stateScore) { stateScore = score; stateProduct = node; }
    }));
    // 상품명 전용 DOM(#productTitle=Amazon)을 상태 객체보다 앞세운다 — 상태 스캔은 안내문 name 필드를 집을 수 있다.
    const title = text(ld.name) || firstText(["#productTitle"]) ||
      text(stateProduct.productName || stateProduct.productTitle || stateProduct.name) || firstText([
      'meta[property="og:title"]', "h1", '[data-testid*="title"]', '[class*="product-title" i]', '[class*="productTitle" i]'
    ]);
    const metaPrice = document.querySelector('meta[property="product:price:amount"], meta[itemprop="price"]');
    // salePrice:0 같은 무효값이 뒤의 유효 후보를 가리지 않도록, 양수로 파싱되는 첫 후보를 채택한다.
    // 상태 객체 스캔: stateProduct 하나에만 의존하지 않고 모든 상태의 양수 salePrice/discountedSalePrice도 후보로 모은다(SPA 재진입 시 JSON-LD 부재 대비).
    const statePrices = [];
    states.forEach((state) => walk(state, (node) => {
      if (Array.isArray(node)) return;
      ["discountedSalePrice", "salePrice", "mobileDiscountedSalePrice"].forEach((key) => {
        const n = Number(node[key]);
        if (Number.isFinite(n) && n > 0) statePrices.push(n);
      });
    }));
    const priceCandidates = [
      offer.price, stateProduct.discountedSalePrice, stateProduct.salePrice, stateProduct.price,
      statePrices[0],
      metaPrice && (metaPrice.content || metaPrice.value),
      // 아마존: buybox 가격 영역만 신뢰 — 전역 [class*=price] 첫 요소는 쿠폰·수출 팝오버 금액을 집는다.
      // buybox가 없으면(배송지 제한·변형 미선택) 가격 미확인(0)으로 남기는 편이 오수집보다 낫다.
      /(^|\.)amazon\./i.test(location.hostname)
        ? firstText(['#corePriceDisplay_desktop_feature_div .a-price .a-offscreen', '#corePrice_feature_div .a-price .a-offscreen', '#apex_desktop .a-price .a-offscreen'])
        : firstText(['[itemprop="price"]', '[class*="price_real"]', '[class*="sale-price" i]', '[class*="price__"]', '[class*="price" i]', '[data-testid*="price"]'])
    ];
    // "할인률 15%" 같은 퍼센트 숫자가 가격으로 오인되지 않도록 % 붙은 숫자는 제거 후 파싱한다.
    const stripPercents = (value) => String(value == null ? "" : value).replace(/[0-9][0-9,\.]*\s*%/g, "");
    const priceText = priceCandidates.map(stripPercents).find((candidate) => parsePrice(candidate) > 0) || "";
    const price = parsePrice(priceText);
    // 정가(할인 전) — 판매가보다 큰 값만 유효. 네이버는 salePrice가 정가이고 discountedSalePrice가 실판매가다.
    const listPrices = [];
    states.forEach((state) => walk(state, (node) => {
      if (Array.isArray(node)) return;
      ["originalPrice", "listPrice", "marketPrice", "consumerPrice", "salePrice", "originPrice", "basePrice"].forEach((key) => {
        const n = Number(node[key]);
        if (Number.isFinite(n) && n > price) listPrices.push(n);
      });
    }));
    // 취소선 정가 — 구체적 정가 클래스(본상품 영역)를 먼저 보고, 범용 del/s는 마지막.
    // 추천 캐러셀 등 타 상품의 del이 섞이므로: ① 명시 recommend류 조상 제외 ② 위치 휴리스틱(페이지 상단
    // 1600px 안 = 구매 영역; 난독화 클래스(스마트스토어)라도 추천 캐러셀은 하단에 있다) ③ 링크(a) 안 제외.
    // 구체적 정가 클래스는 명시 recommend류 조상만 배제(쿠팡 .origin-price는 구매영역이라도 a 안에 있다).
    // 범용 del/s는 링크 내부·페이지 하단(추천 캐러셀)까지 걸러야 타 상품 원가를 집지 않는다.
    const specificStrike = ['[class*="price-before" i]', '[class*="origin-price" i]', '[class*="price-original" i]', '[class*="price_original" i]', '[class*="market-price" i]', '[class*="base-price" i]', '.basisPrice .a-offscreen', '.a-price.a-text-price .a-offscreen'];
    const genericStrike = ['[class*="original" i][class*="price" i]', "del", "s"];
    const inRecommend = (node) => !!node.closest('[class*="recommend" i], [class*="related" i], [class*="similar" i], [class*="carousel" i], [class*="curation" i], [class*="together" i]');
    const isForeignGeneric = (node) => {
      if (inRecommend(node)) return true;
      if (node.closest("a")) return true; // 타 상품 카드로 가는 링크 내부
      const top = node.getBoundingClientRect().top + window.scrollY;
      return !(top >= 0 && top < 1600);
    };
    let strikePrice = 0;
    const pickStrike = (selectors, reject) => {
      for (const selector of selectors) {
        if (strikePrice) return;
        for (const node of [...document.querySelectorAll(selector)].slice(0, 8)) {
          if (reject(node)) continue;
          const n = parsePrice(stripPercents(node.textContent));
          if (n > price) { strikePrice = n; return; }
        }
      }
    };
    pickStrike(specificStrike, inRecommend);
    pickStrike(genericStrike, isForeignGeneric);
    const listCandidates = listPrices.filter((n) => n > price);
    // 상태 객체 정가(최솟값)보다 본상품 DOM 취소선 정가를 우선한다.
    const listPrice = strikePrice || (listCandidates.length ? Math.min(...listCandidates) : 0);
    // 배송비 — 상태 객체 우선, 없으면 본문 텍스트의 "배송비 N원"/"무료배송" 패턴. -1은 미확인.
    let shippingFee = -1;
    states.forEach((state) => walk(state, (node, path) => {
      if (shippingFee >= 0 || Array.isArray(node)) return;
      Object.entries(node).forEach(([key, value]) => {
        if (shippingFee >= 0) return;
        if (/^(?:deliveryFee|baseFee|shippingFee|deliveryCharge|shippingPrice|deliveryPrice)$/i.test(key)) {
          const n = Number(value);
          if (Number.isFinite(n) && n >= 0) shippingFee = Math.trunc(n);
        }
        if (/deliveryFeeType|shippingType/i.test(key) && /^(?:FREE|CONDITIONAL_FREE)$/i.test(String(value))) shippingFee = 0;
      });
    }));
    if (shippingFee < 0) {
      const bodyText = (document.body.innerText || "").slice(0, 40000);
      if (/무료배송|배송비\s*무료|배송비\s*0원/.test(bodyText)) shippingFee = 0;
      else {
        const m = bodyText.match(/배송비[^0-9\n]{0,10}([0-9][0-9,\.]{2,10})\s*원/);
        if (m) { const n = parsePrice(m[1]); if (n > 0 && n <= 100000) shippingFee = n; }
      }
    }
    const stockCandidate = [
      stateProduct.stockQuantity, stateProduct.availableStock, stateProduct.inventoryQuantity,
      stateProduct.stock, offer.inventoryLevel && (offer.inventoryLevel.value || offer.inventoryLevel)
    ].map(Number).find(Number.isFinite);
    // 아마존은 숫자 재고를 공개하지 않고 상태만 표시 — #availability를 해석한다.
    // "Only N left"는 그 수치, 재고 있음은 99(구매대행 운영 재고 기본), 품절 문구는 0, 그 외엔 미상(-1) 유지.
    let stockResolved = stockCandidate == null ? -1 : Math.max(0, Math.trunc(stockCandidate));
    if (stockCandidate == null && /(^|\.)amazon\./i.test(location.hostname)) {
      const avail = text(document.querySelector("#availability")?.textContent) + " " + String(offer.availability || "");
      const leftMatch = avail.match(/(?:Only\s*)?([0-9]{1,3})\s*(?:left in stock|개(?:만)?\s*남음)/i);
      if (leftMatch) stockResolved = parseInt(leftMatch[1], 10);
      else if (/OutOfStock|unavailable|재고 없음|품절|구매할 수 없/i.test(avail)) stockResolved = 0;
      // #availability가 없는 페이지도 많다 — 장바구니/바로구매 버튼이 있으면 구매 가능 = 재고 있음
      else if (/InStock|In Stock|재고 있음|바로 구매 가능/i.test(avail) || document.querySelector("#add-to-cart-button, #buy-now-button")) stockResolved = 99;
    }
    const imageMetas = [...document.querySelectorAll(
      'meta[property="og:image"], meta[property="og:image:secure_url"], meta[name="twitter:image"], meta[name="twitter:image:src"]'
    )].map((meta) => normalizedImageUrl(meta.content));
    const imageLink = normalizedImageUrl(document.querySelector('link[rel="image_src"]')?.href || "");
    const ldImages = (Array.isArray(ld.image) ? ld.image : [ld.image])
      .map((image) => image && typeof image === "object" ? (image.url || image.contentUrl || "") : image);
    const stateImages = [];
    states.forEach((state) => walk(state, (node, path) => {
      if (Array.isArray(node)) return;
      Object.entries(node).forEach(([key, value]) => {
        if (typeof value !== "string" || !/^(?:https?:)?\/\//i.test(value)) return;
        const locationKey = `${path.join(".")}.${key}`;
        // P7: naver 도메인/확장자 편향 제거 — 이미지 위치 키만으로 채택(쿠팡/아마존 등 무확장자 CDN 포함).
        //     명백한 비이미지(스크립트·폰트·svg 스프라이트 등)만 제외한다.
        //     hiRes/large=Amazon colorImages, imagePathList/imageUrl=AliExpress imageModule.
        if (/representativeImage|optionalImages|productImages|imageUrl|image\.url|hiRes$|\.large$|imagePathList|imgUrl$|mainUrl$/i.test(locationKey) && !NON_IMAGE_URL.test(value)) stateImages.push(absolute(value));
      });
    }));
    const domImages = imagesFrom(document).filter((url) => url && !NON_IMAGE_URL.test(url));
    const details = detailData(states);
    // 아마존: 상품 갤러리(landingImage·dynamic-image·altImages)를 최우선으로 뽑고,
    // 페이지 전역 이미지에 섞여 들어오는 스프라이트/광고(/images/G/, al-na)를 걸러낸다.
    const isAmazonPage = /(^|\.)amazon\./i.test(location.hostname);
    const amazonGalleryImages = () => {
      if (!isAmazonPage) return [];
      const out = [];
      const upsize = (u) => String(u || "").replace(/\._[^./]+_\./, ".");
      const li = document.querySelector("#landingImage, #imgBlkFront");
      if (li) {
        out.push(li.getAttribute("data-old-hires") || "");
        const dyn = li.getAttribute("data-a-dynamic-image");
        if (dyn) { try { Object.keys(JSON.parse(dyn)).forEach((u) => out.push(u)); } catch (e) { /* 무시 */ } }
        out.push(li.currentSrc || li.src || "");
      }
      document.querySelectorAll("#altImages img, #imageBlockThumbs img").forEach((img) => out.push(upsize(img.src)));
      return out.filter(Boolean);
    };
    let images = unique([
      ...amazonGalleryImages(),
      representativeFromStates(states),
      ...ldImages,
      stateProduct.representativeImageUrl,
      ...stateImages,
      ...imageMetas,
      imageLink,
      visualMainImage(),
      ...domImages,
      ...rawImageUrls()
    ].map(normalizedImageUrl));
    if (isAmazonPage) {
      // 상품 이미지 공간(/images/I/)만 허용 — 네비 스프라이트·아이콘·광고 에셋 제거
      const productOnly = images.filter((u) => /(?:media-amazon|images-amazon)\.com\/images\/I\//i.test(u));
      if (productOnly.length) images = productOnly;
      // 같은 사진의 사이즈 변형(data-a-dynamic-image의 _AC_SX425_ 등)을 사이즈 토큰 제거로
      // 원본 URL에 합친다 — 변형 8종이 각각 저장되면 10장 상한에 실사진이 잘린다.
      // 비디오 재생버튼 오버레이 썸네일(.SS40_PKmb-play-button-overlay…)은 상품 사진이 아니므로 제외.
      images = unique(images.filter((u) => !/play-button-overlay/i.test(u)).map((u) => u.replace(/\._[^./]+_\./, ".")));
    }
    const options = extractOptions(states);
    const productDetails = amazonProductDetails();
    const keywords = extractKeywords(ld, states, title);
    // 구매대행·위탁·리셀 등 모든 수집에서 소스 고유 상품번호를 product_id로 확보한다 —
    // 이 값이 source_sku와 WEB- SKU 해시의 원본이라, 못 뽑으면 URL 해시가 되어
    // 추적 파라미터마다 같은 상품이 다른 SKU로 중복 생성된다. ld.sku가 없는 사이트는
    // URL 경로/쿼리의 상품번호를 사이트별 패턴으로 뽑는다.
    const sourceProductId = () => {
      const h = location.hostname;
      const qs = new URL(location.href).searchParams;
      const fromPath = (re) => text((location.pathname.match(re) || [])[1]);
      if (isAmazonPage) {
        // 아마존은 상품 하나당 키가 부모 ASIN 1개 — URL의 ASIN은 선택된 변형(자식)이라
        // 어떤 변형을 보고 수집했느냐에 따라 키가 달라진다. 부모 ASIN을 최우선으로 쓰고
        // (변형 없는 상품은 부모가 없으므로) URL·#ASIN 입력값으로 폴백한다.
        const parentAsin = text(document.querySelector('#parentASIN, input[name="parentASIN"]')?.value);
        return parentAsin
          || fromPath(/\/(?:dp|gp\/product|gp\/aw\/d)\/([A-Z0-9]{10})(?:[/?]|$)/i)
          || text(document.querySelector('#ASIN, input[name="ASIN"]')?.value);
      }
      if (/coupang\./i.test(h)) return fromPath(/\/vp\/products\/(\d+)/i) || text(qs.get("itemId"));
      if (/aliexpress\./i.test(h)) return fromPath(/\/item\/(\d+)(?:\.html)?/i);
      if (/(?:smartstore|brand|shopping)\.naver\./i.test(h)) return fromPath(/\/products\/(\d+)/i) || text(qs.get("productNo"));
      if (/11st\.co\.kr/i.test(h)) return fromPath(/\/products\/(?:pa\/)?(\d+)/i) || text(qs.get("prdNo"));
      if (/gmarket\./i.test(h)) return text(qs.get("goodscode") || qs.get("goodsCode"));
      if (/auction\.co\.kr/i.test(h)) return text(qs.get("itemno") || qs.get("ItemNo"));
      if (/domeggook\./i.test(h)) return fromPath(/^\/(\d{6,})/);
      return "";
    };
    const id = text(ld.sku || ld.productID || ld.mpn || sourceProductId() || new URL(location.href).searchParams.get("itemId") || new URL(location.href).searchParams.get("productNo"));
    return {
      source: siteName(), url: location.href, product_id: id, title,
      price,
      list_price: listPrice,
      shipping_fee: shippingFee,
      currency: detectCurrency(offer.priceCurrency || document.querySelector('meta[property="product:price:currency"]')?.content, priceText),
      stock: stockResolved, image_url: images[0] || "", images: images.slice(0, 30), detail_html: details.html,
      detail_images: details.images.slice(0, 100), options,
      image_ocr: imageOcrPlan(details, options, title),
      page_html: cleanHtmlForCodex(),
      product_details: productDetails,
      keywords,
      brand: text(ld.brand && (ld.brand.name || ld.brand)), manufacturer: text(ld.manufacturer && (ld.manufacturer.name || ld.manufacturer)),
      collection_stats: {
        list_price: listPrice,
        shipping_fee: shippingFee,
        images: images.length,
        detail_images: details.images.length,
        option_groups: options.groups.length,
        option_items: options.groups.reduce((sum, group) => sum + group.items.length, 0),
        keywords: keywords.length,
        product_detail_sections: Object.keys(productDetails).length,
        image_ocr_targets: imageOcrPlan(details, options, title).ocr_images.length,
        embedded_states: states.length
      }
    };
  }

  async function loadFullPage() {
    const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    let previousHeight = 0;
    let stableCount = 0;
    for (let index = 0; index < 80; index += 1) {
      const height = Math.max(document.body.scrollHeight, document.documentElement.scrollHeight);
      const next = Math.min(window.scrollY + Math.max(500, Math.floor(window.innerHeight * 0.8)), height);
      window.scrollTo({ top: next, behavior: "smooth" });
      await wait(220);
      const updatedHeight = Math.max(document.body.scrollHeight, document.documentElement.scrollHeight);
      const atBottom = window.scrollY + window.innerHeight >= updatedHeight - 40;
      stableCount = updatedHeight === previousHeight && atBottom ? stableCount + 1 : 0;
      previousHeight = updatedHeight;
      if (stableCount >= 3) break;
    }
    await wait(1200);
    window.scrollTo({ top: 0, behavior: "smooth" });
    await wait(700);
  }

  chrome.runtime.onMessage.addListener((message, _sender, respond) => {
    if (message.type !== "collect_page") return;
    (async () => {
      await loadFullPage();
      const networkStates = await networkProductStates();
      const product = collect(networkStates);
      product.collection_mode = ["new", "update", "price_stock"].includes(message.mode) ? message.mode : "new";
      if (!product.title) throw new Error("상품명을 찾지 못했습니다. 상품 상세 페이지에서 다시 시도해 주세요.");
      respond({ ok: true, stats: product.collection_stats, product });
    })().catch((error) => respond({ ok: false, error: error.message || String(error) }));
    return true;
  });
})();
