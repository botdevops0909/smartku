//! Cloudflare R2 (S3 호환 API) 업로드 — SigV4 서명 직접 구현.
//! 이미지 공개 호스팅과 DB 백업에 사용한다. hmac/sha2/hex 기존 의존성만 사용.

use hmac::{Hmac, Mac};

/// 통일 네이밍 체계 — 버킷·키 경로는 전부 이 상수에서 나온다 (앱 슬러그: sku)
pub const BUCKET_IMAGES: &str = "sku-images";
pub const BUCKET_DB: &str = "sku-db";
pub const KEY_DB_LIVE: &str = "db/sku-live.db";
/// 중앙 DB — 카테고리(마켓 원본·매핑) 전용. 모든 컴퓨터가 공유하며 개인 DB와 분리 동기화된다.
pub const KEY_DB_BACKUPS: &str = "db/backups";
pub const KEY_IMAGES: &str = "images";
pub const KEY_DETAIL: &str = "detail";
/// D1 버전 원장 — R2 스냅샷의 세대 번호를 관리한다 (R2=저장, D1=조정).
/// 원격 변경 감지가 "36MB 전체 다운로드 후 해시 비교"에서 "정수 1개 조회"로 바뀐다.
/// 기본 DB명 — 설정(d1_database)이 비어 있으면 이 이름을 쓴다.
pub const D1_DB: &str = "sku-sync";
use sha2::{Digest, Sha256};

/// 설정 페이지에서 사용자가 직접 등록하는 Cloudflare 자격/버킷 정보.
/// 계정·키는 공통, 버킷은 이미지/DB 백업 용도별로 나눈다.
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct R2Config {
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,
    /// 이미지 버킷명
    #[serde(default)]
    pub image_bucket: String,
    /// 이미지 공개 URL 베이스 (버킷의 r2.dev 공개 URL 또는 커스텀 도메인)
    #[serde(default)]
    pub image_public_base: String,
    /// DB 백업 버킷명 (비우면 이미지 버킷 사용)
    #[serde(default)]
    pub db_bucket: String,
    /// 원격 DB 자동 동기화 — 시작 시 원격이 최신이면 내려받고, 변경 시 자동 업로드
    #[serde(default)]
    pub remote_db: bool,
    /// 로컬에 설치된 wrangler CLI 사용 (API 키 입력 불필요, `wrangler login` 세션 이용)
    #[serde(default)]
    pub use_wrangler: bool,
    /// D1 버전 원장 DB명 (비우면 기본 sku-sync)
    #[serde(default)]
    pub d1_database: String,
}

impl R2Config {
    /// D1 원장 DB명 — 설정값 우선, 비우면 기본 sku-sync.
    pub fn d1_db(&self) -> &str {
        let v = self.d1_database.trim();
        if v.is_empty() {
            D1_DB
        } else {
            v
        }
    }
    pub fn ready(&self) -> bool {
        if self.use_wrangler {
            return true;
        }
        !self.account_id.trim().is_empty()
            && !self.access_key.trim().is_empty()
            && !self.secret_key.trim().is_empty()
    }
    pub fn image_ready(&self) -> bool {
        self.ready()
            && !self.image_bucket.trim().is_empty()
            && !self.image_public_base.trim().is_empty()
    }
}

fn hmac256(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/* ───────── wrangler CLI 경로 (로그인 셸로 PATH 해결 — GUI 앱은 PATH 미상속) ───────── */

/// wrangler가 없으면 npm 전역 설치로 자동 확보
pub async fn ensure_wrangler() -> Result<(), String> {
    if wrangler_path().is_ok() {
        return Ok(());
    }
    let out = tauri::async_runtime::spawn_blocking(|| {
        std::process::Command::new("/bin/zsh")
            .args(["-lc", "npm i -g wrangler"])
            .output()
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    if !out.status.success() {
        return Err(format!(
            "wrangler 자동 설치 실패 (Node/npm 필요): {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    wrangler_path().map(|_| ())
}

pub fn wrangler_path() -> Result<String, String> {
    let out = std::process::Command::new("/bin/zsh")
        .args(["-lc", "command -v wrangler"])
        .output()
        .map_err(|e| e.to_string())?;
    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if p.is_empty() {
        Err("wrangler CLI를 찾을 수 없습니다 — 터미널에서 `npm i -g wrangler` 후 `wrangler login`을 실행해 주세요".into())
    } else {
        Ok(p)
    }
}

/// wrangler 명령 실행 (블로킹 작업은 별도 스레드). stdin_yes=true면 확인 프롬프트에 y 입력.
pub async fn wrangler_run(
    account_id: &str,
    args: Vec<String>,
    stdin_yes: bool,
) -> Result<String, String> {
    let path = wrangler_path()?;
    let account = account_id.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Write;
        use std::process::Stdio;
        let mut cmd = std::process::Command::new(&path);
        cmd.args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin_yes {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        if !account.is_empty() {
            cmd.env("CLOUDFLARE_ACCOUNT_ID", &account);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("wrangler 실행 실패: {}", e))?;
        if stdin_yes {
            if let Some(mut sin) = child.stdin.take() {
                let _ = sin.write_all(b"y\n");
            }
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() {
            Ok(text)
        } else {
            Err(format!(
                "wrangler 오류: {}",
                text.chars().take(400).collect::<String>()
            ))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 오브젝트 키를 URL 인코딩이 필요 없는 안전한 형태로 생성 (타임스탬프 + ASCII stem + 확장자)
pub fn safe_key(name: &str) -> String {
    let path = std::path::Path::new(name);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_lowercase();
    let stem: String = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(40)
        .collect();
    let stem = if stem.is_empty() {
        "img".to_string()
    } else {
        stem
    };
    format!(
        "{}-{}.{}",
        chrono::Utc::now().format("%Y%m%d%H%M%S%3f"),
        stem,
        ext
    )
}

/// R2에 PUT 업로드. key는 URL-안전 문자만 사용해야 한다 (safe_key 사용 권장).
pub async fn r2_put(
    cfg: &R2Config,
    bucket: &str,
    key: &str,
    bytes: Vec<u8>,
    content_type: &str,
) -> Result<(), String> {
    if cfg.use_wrangler {
        let tmp = std::env::temp_dir().join(format!(
            "dta_up_{}_{}",
            std::process::id(),
            key.replace('/', "_")
        ));
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        let res = wrangler_run(
            &cfg.account_id,
            vec![
                "r2".into(),
                "object".into(),
                "put".into(),
                format!("{}/{}", bucket.trim(), key),
                "--file".into(),
                tmp.display().to_string(),
                "--content-type".into(),
                content_type.to_string(),
                "--remote".into(),
            ],
            false,
        )
        .await;
        let _ = std::fs::remove_file(&tmp);
        return res.map(|_| ());
    }
    let host = format!("{}.r2.cloudflarestorage.com", cfg.account_id.trim());
    let uri = format!("/{}/{}", bucket.trim(), key);
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let short_date = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(&bytes);
    let signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "PUT\n{}\n\ncontent-type:{}\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n\n{}\n{}",
        uri, content_type, host, payload_hash, amz_date, signed_headers, payload_hash
    );
    let scope = format!("{}/auto/s3/aws4_request", short_date);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical.as_bytes())
    );
    let k = hmac256(
        format!("AWS4{}", cfg.secret_key.trim()).as_bytes(),
        &short_date,
    );
    let k = hmac256(&k, "auto");
    let k = hmac256(&k, "s3");
    let k = hmac256(&k, "aws4_request");
    let signature = hex::encode(hmac256(&k, &string_to_sign));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.access_key.trim(),
        scope,
        signed_headers,
        signature
    );

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .put(format!("https://{}{}", host, uri))
        .header("Authorization", auth)
        .header("Content-Type", content_type)
        .header("x-amz-content-sha256", payload_hash)
        .header("x-amz-date", amz_date)
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("R2 업로드 실패: {}", e))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "R2 업로드 실패({}): {}",
            status,
            body.chars().take(300).collect::<String>()
        ));
    }
    Ok(())
}

/// R2 HEAD — 객체의 Last-Modified만 조회 (본문 전송 없음). 404면 Ok(None).
pub async fn r2_head(
    cfg: &R2Config,
    bucket: &str,
    key: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let host = format!("{}.r2.cloudflarestorage.com", cfg.account_id.trim());
    let uri = format!("/{}/{}", bucket.trim(), key);
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let short_date = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(b"");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "HEAD\n{}\n\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n\n{}\n{}",
        uri, host, payload_hash, amz_date, signed_headers, payload_hash
    );
    let scope = format!("{}/auto/s3/aws4_request", short_date);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical.as_bytes())
    );
    let k = hmac256(
        format!("AWS4{}", cfg.secret_key.trim()).as_bytes(),
        &short_date,
    );
    let k = hmac256(&k, "auto");
    let k = hmac256(&k, "s3");
    let k = hmac256(&k, "aws4_request");
    let signature = hex::encode(hmac256(&k, &string_to_sign));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.access_key.trim(),
        scope,
        signed_headers,
        signature
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .head(format!("https://{}{}", host, uri))
        .header("Authorization", auth)
        .header("x-amz-content-sha256", payload_hash)
        .header("x-amz-date", amz_date)
        .send()
        .await
        .map_err(|e| format!("R2 조회 실패: {}", e))?;
    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("R2 조회 실패({})", resp.status()));
    }
    Ok(resp
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
        .map(|d| d.with_timezone(&chrono::Utc)))
}

/// R2 객체 삭제. 존재하지 않는 키 삭제도 성공으로 처리된다(S3 DELETE 의미론).
pub async fn r2_delete(cfg: &R2Config, bucket: &str, key: &str) -> Result<(), String> {
    if cfg.use_wrangler {
        return wrangler_run(
            &cfg.account_id,
            vec![
                "r2".into(),
                "object".into(),
                "delete".into(),
                format!("{}/{}", bucket.trim(), key),
                "--remote".into(),
            ],
            false,
        )
        .await
        .map(|_| ());
    }
    let host = format!("{}.r2.cloudflarestorage.com", cfg.account_id.trim());
    let uri = format!("/{}/{}", bucket.trim(), key);
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let short_date = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(b"");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "DELETE\n{}\n\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n\n{}\n{}",
        uri, host, payload_hash, amz_date, signed_headers, payload_hash
    );
    let scope = format!("{}/auto/s3/aws4_request", short_date);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical.as_bytes())
    );
    let k = hmac256(
        format!("AWS4{}", cfg.secret_key.trim()).as_bytes(),
        &short_date,
    );
    let k = hmac256(&k, "auto");
    let k = hmac256(&k, "s3");
    let k = hmac256(&k, "aws4_request");
    let signature = hex::encode(hmac256(&k, &string_to_sign));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.access_key.trim(),
        scope,
        signed_headers,
        signature
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .delete(format!("https://{}{}", host, uri))
        .header("Authorization", auth)
        .header("x-amz-content-sha256", payload_hash)
        .header("x-amz-date", amz_date)
        .send()
        .await
        .map_err(|e| format!("R2 삭제 실패: {}", e))?;
    if !resp.status().is_success() && resp.status().as_u16() != 404 {
        return Err(format!("R2 삭제 실패({})", resp.status()));
    }
    Ok(())
}

/// R2에서 GET. 404면 Ok(None). 성공 시 (본문, Last-Modified) 반환.
pub async fn r2_get(
    cfg: &R2Config,
    bucket: &str,
    key: &str,
) -> Result<Option<(Vec<u8>, Option<chrono::DateTime<chrono::Utc>>)>, String> {
    if cfg.use_wrangler {
        let tmp = std::env::temp_dir().join(format!(
            "dta_dl_{}_{}",
            std::process::id(),
            key.replace('/', "_")
        ));
        let _ = std::fs::remove_file(&tmp);
        let res = wrangler_run(
            &cfg.account_id,
            vec![
                "r2".into(),
                "object".into(),
                "get".into(),
                format!("{}/{}", bucket.trim(), key),
                "--file".into(),
                tmp.display().to_string(),
                "--remote".into(),
            ],
            false,
        )
        .await;
        return match res {
            Ok(_) => {
                let bytes = std::fs::read(&tmp).map_err(|e| e.to_string())?;
                let _ = std::fs::remove_file(&tmp);
                Ok(Some((bytes, None)))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                let low = e.to_lowercase();
                if low.contains("does not exist")
                    || low.contains("not found")
                    || low.contains("10007")
                {
                    Ok(None)
                } else {
                    Err(e)
                }
            }
        };
    }
    let host = format!("{}.r2.cloudflarestorage.com", cfg.account_id.trim());
    let uri = format!("/{}/{}", bucket.trim(), key);
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let short_date = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(b"");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!(
        "GET\n{}\n\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n\n{}\n{}",
        uri, host, payload_hash, amz_date, signed_headers, payload_hash
    );
    let scope = format!("{}/auto/s3/aws4_request", short_date);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical.as_bytes())
    );
    let k = hmac256(
        format!("AWS4{}", cfg.secret_key.trim()).as_bytes(),
        &short_date,
    );
    let k = hmac256(&k, "auto");
    let k = hmac256(&k, "s3");
    let k = hmac256(&k, "aws4_request");
    let signature = hex::encode(hmac256(&k, &string_to_sign));
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.access_key.trim(),
        scope,
        signed_headers,
        signature
    );

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(format!("https://{}{}", host, uri))
        .header("Authorization", auth)
        .header("x-amz-content-sha256", payload_hash)
        .header("x-amz-date", amz_date)
        .send()
        .await
        .map_err(|e| format!("R2 다운로드 실패: {}", e))?;
    let status = resp.status();
    if status.as_u16() == 404 {
        return Ok(None);
    }
    let last_modified = resp
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
        .map(|d| d.with_timezone(&chrono::Utc));
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "R2 다운로드 실패({}): {}",
            status,
            body.chars().take(300).collect::<String>()
        ));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    Ok(Some((bytes, last_modified)))
}

/* ───────── D1 버전 원장 (100% R2 + D1 구조) ─────────
R2 = 데이터 본체(스냅샷 저장), D1 = 세대(version)·해시·작성자 원장.
업로드: R2 put 성공 후 D1에 version+1 기록.
수신: D1에서 version 정수만 조회(수 KB) → 내 세대보다 크면 그때만 R2 GET(36MB).
D1 접근은 wrangler CLI(`d1 execute --json --remote`) — 로그인 세션 재사용, API 키 불필요. */

#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncVersion {
    pub version: i64,
    pub hash: String,
    pub writer: String,
    pub updated_at: String,
}

fn d1_json_rows(raw: &str) -> Option<serde_json::Value> {
    // wrangler --json 출력에서 JSON 배열/객체 시작점을 찾아 파싱 (앞에 배너 텍스트가 붙을 수 있음)
    let start = raw.find('[').or_else(|| raw.find('{'))?;
    serde_json::from_str::<serde_json::Value>(raw[start..].trim()).ok()
}

/// D1에 sync_state 테이블을 보장한다 (id=1 한 행짜리 원장).
pub async fn d1_ensure_schema(account_id: &str, db: &str) -> Result<(), String> {
    let sql = "CREATE TABLE IF NOT EXISTS sync_state (id INTEGER PRIMARY KEY CHECK (id=1), version INTEGER NOT NULL DEFAULT 0, hash TEXT NOT NULL DEFAULT '', writer TEXT NOT NULL DEFAULT '', updated_at TEXT NOT NULL DEFAULT ''); INSERT OR IGNORE INTO sync_state (id, version) VALUES (1, 0);";
    wrangler_run(
        account_id,
        vec![
            "d1".into(),
            "execute".into(),
            db.into(),
            "--command".into(),
            sql.into(),
            "--json".into(),
            "--remote".into(),
        ],
        false,
    )
    .await
    .map(|_| ())
}

/// D1 데이터베이스가 없으면 생성한다 (이미 있으면 그대로 통과).
pub async fn d1_ensure_database(account_id: &str, db: &str) -> Result<(), String> {
    let listed = wrangler_run(
        account_id,
        vec!["d1".into(), "list".into(), "--json".into()],
        false,
    )
    .await?;
    let exists = d1_json_rows(&listed)
        .and_then(|v| v.as_array().cloned())
        .map(|rows| rows.iter().any(|r| r["name"].as_str() == Some(db)))
        .unwrap_or(false);
    if !exists {
        wrangler_run(
            account_id,
            vec!["d1".into(), "create".into(), db.into()],
            false,
        )
        .await?;
    }
    d1_ensure_schema(account_id, db).await
}

/// 현재 원격 세대 조회 — 실패/미구성 시 Err (호출자가 해시 폴백).
pub async fn d1_get_version(account_id: &str, db: &str) -> Result<SyncVersion, String> {
    let raw = wrangler_run(
        account_id,
        vec![
            "d1".into(),
            "execute".into(),
            db.into(),
            "--command".into(),
            "SELECT version, hash, writer, updated_at FROM sync_state WHERE id=1".into(),
            "--json".into(),
            "--remote".into(),
        ],
        false,
    )
    .await?;
    let v = d1_json_rows(&raw).ok_or("D1 응답 파싱 실패")?;
    let row = v[0]["results"][0].clone();
    if row.is_null() {
        return Err("D1 sync_state 행 없음".into());
    }
    Ok(SyncVersion {
        version: row["version"].as_i64().unwrap_or(0),
        hash: row["hash"].as_str().unwrap_or("").to_string(),
        writer: row["writer"].as_str().unwrap_or("").to_string(),
        updated_at: row["updated_at"].as_str().unwrap_or("").to_string(),
    })
}

/// 업로드 완료 후 세대 올리기 — 옵티미스틱 락: 내가 알던 세대(expected)일 때만 +1.
/// 다른 컴퓨터가 먼저 올렸으면(세대 불일치) 변경 0행 → Err로 알려 충돌을 감지한다.
pub async fn d1_bump_version(
    account_id: &str,
    db: &str,
    expected: i64,
    new_hash: &str,
    writer: &str,
) -> Result<i64, String> {
    let sql = format!(
        "UPDATE sync_state SET version=version+1, hash='{}', writer='{}', updated_at=datetime('now') WHERE id=1 AND version={}; SELECT version FROM sync_state WHERE id=1;",
        new_hash.replace('\'', ""),
        writer.replace('\'', "").chars().take(60).collect::<String>(),
        expected
    );
    let raw = wrangler_run(
        account_id,
        vec![
            "d1".into(),
            "execute".into(),
            db.into(),
            "--command".into(),
            sql,
            "--json".into(),
            "--remote".into(),
        ],
        false,
    )
    .await?;
    let v = d1_json_rows(&raw).ok_or("D1 응답 파싱 실패")?;
    // 마지막 문장(SELECT)의 결과에서 현재 세대 확인
    let results = v.as_array().cloned().unwrap_or_default();
    let last = results.last().cloned().unwrap_or(serde_json::Value::Null);
    let now_version = last["results"][0]["version"].as_i64().unwrap_or(-1);
    if now_version == expected + 1 {
        Ok(now_version)
    } else {
        Err(format!(
            "세대 충돌 — 예상 {} → 실제 {} (다른 컴퓨터가 먼저 저장)",
            expected, now_version
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn d1_json_rows_skips_banner() {
        let raw = "⛅️ wrangler 4.95.0\n────\n[{\"results\":[{\"version\":7,\"hash\":\"abc\",\"writer\":\"mac\",\"updated_at\":\"2026-07-16\"}],\"success\":true}]";
        let v = super::d1_json_rows(raw).expect("파싱");
        assert_eq!(v[0]["results"][0]["version"].as_i64(), Some(7));
    }

    #[test]
    fn safe_key_strips_non_ascii() {
        let k = super::safe_key("블루투스 이어폰(프로).jpg");
        assert!(k.ends_with(".jpg"));
        assert!(k
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'));
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn cfg() -> R2Config {
        R2Config::default()
    }

    /// UT-P2-010 (SYNC-001): Cloudflare 설정이 없으면 원격 모드로 진입하지 않는다.
    #[test]
    fn remote_mode_requires_complete_credentials() {
        // 아무 것도 설정하지 않은 기본값 — 원격 준비 안 됨
        assert!(!cfg().ready());
        assert!(!cfg().image_ready());

        // 일부만 채운 경우도 준비되지 않았다
        let mut partial = cfg();
        partial.account_id = "acc".into();
        assert!(!partial.ready());
        partial.access_key = "key".into();
        assert!(!partial.ready());
        partial.secret_key = "  ".into();
        assert!(!partial.ready(), "공백은 값으로 치지 않는다");

        // 셋을 모두 채우면 준비 완료
        partial.secret_key = "secret".into();
        assert!(partial.ready());
        // 이미지 게시는 버킷·공개 URL까지 있어야 한다
        assert!(!partial.image_ready());
        partial.image_bucket = "images".into();
        assert!(!partial.image_ready());
        partial.image_public_base = "https://cdn.example.com".into();
        assert!(partial.image_ready());

        // wrangler 모드는 키 없이도 준비된 것으로 본다 (로그인 세션 사용)
        let mut wrangler = cfg();
        wrangler.use_wrangler = true;
        assert!(wrangler.ready());
        assert!(!wrangler.image_ready(), "이미지 게시는 버킷 설정이 여전히 필요하다");
    }

    /// UT-P2-010 (SYNC-006): D1 원장 DB명은 설정값 우선, 비우면 기본값을 쓴다.
    #[test]
    fn d1_database_name_falls_back_to_the_default() {
        assert_eq!(cfg().d1_db(), D1_DB);
        let mut named = cfg();
        named.d1_database = "  ".into();
        assert_eq!(named.d1_db(), D1_DB);
        named.d1_database = " my-ledger ".into();
        assert_eq!(named.d1_db(), "my-ledger");
    }

    /// UT-P1-035 (SYNC-007): D1 응답 파싱은 배너·비정상 출력에서 값을 지어내지 않는다.
    #[test]
    fn d1_row_parsing_rejects_non_json_output() {
        for raw in [
            "",
            "⛅️ wrangler 4.95.0",
            "Error: not logged in",
            "{not json}",
            "[unterminated",
        ] {
            assert!(d1_json_rows(raw).is_none(), "{raw:?}");
        }
        // 정상 출력은 배너를 건너뛰고 파싱한다
        let ok = d1_json_rows("배너\n[{\"results\":[{\"version\":3}],\"success\":true}]").unwrap();
        assert_eq!(ok[0]["results"][0]["version"], 3);
    }

    /// UT-P1-018 (IMG-003): 게시 키는 안전한 ASCII로 정규화되고 확장자를 보존한다.
    #[test]
    fn public_object_keys_are_ascii_safe_and_keep_the_extension() {
        // 확장자는 소문자로 정규화된다 (같은 파일이 대소문자 차이로 두 번 올라가지 않게)
        for (input, ext) in [
            ("블루투스 이어폰(프로).jpg", ".jpg"),
            ("상품 사진 01.PNG", ".png"),
            ("a/b/../c.webp", ".webp"),
            ("emoji🔥.jpeg", ".jpeg"),
        ] {
            let key = safe_key(input);
            assert!(key.ends_with(ext), "{input} → {key}");
            assert!(
                key.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'),
                "{input} → {key}"
            );
            assert!(!key.contains(".."), "{input} → {key}: 경로 탈출 금지");
            assert!(!key.contains('/'), "{input} → {key}: 경로 구분자 금지");
        }
        // 같은 이름은 항상 같은 키 (재업로드 방지 캐시가 성립한다)
        assert_eq!(safe_key("사진.jpg"), safe_key("사진.jpg"));
    }
}
