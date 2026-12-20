//! Stand-in for the Server API: mints PowerSync JWTs and accepts uploads.
//! Records are append-only: only PUT ops are accepted, inserted with ON CONFLICT DO NOTHING.

use std::sync::Arc;

use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

const KID: &str = "meissa-dev-1";

struct AppState {
    pool: Pool,
    enc: EncodingKey,
    dec: DecodingKey,
    audience: String,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    sub: String,
    aud: String,
    iat: u64,
    exp: u64,
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing env var {name}"))
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_env_filter("info").init();

    // k in the JWKS is base64url of the raw key bytes.
    let key = URL_SAFE_NO_PAD
        .decode(env("POWERSYNC_CLIENT_AUTH_KEY"))
        .expect("POWERSYNC_CLIENT_AUTH_KEY must be base64url");

    // Supabase pooler, session mode (IPv4). Its CA is not in the system roots, so the
    // prototype skips certificate verification for this hop only.
    let mut pg = tokio_postgres::Config::new();
    pg.host("aws-1-eu-west-1.pooler.supabase.com")
        .port(5432)
        .user(env("SUPABASE_DB_USER"))
        .password(env("SUPABASE_DB_PASSWORD"))
        .dbname("postgres");
    let tls = postgres_native_tls::MakeTlsConnector::new(
        native_tls::TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap(),
    );
    let mgr = Manager::from_config(
        pg,
        tls,
        ManagerConfig { recycling_method: RecyclingMethod::Fast },
    );
    let pool = Pool::builder(mgr).max_size(4).build().unwrap();

    let state = Arc::new(AppState {
        pool,
        enc: EncodingKey::from_secret(&key),
        dec: DecodingKey::from_secret(&key),
        audience: env("POWERSYNC_URL"),
    });

    let app = Router::new()
        .route("/token", get(token))
        .route("/upload", post(upload))
        .with_state(state);

    let addr = std::env::var("BACKEND_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    tracing::info!("listening on {addr}");
    axum::serve(tokio::net::TcpListener::bind(addr).await.unwrap(), app)
        .await
        .unwrap();
}

#[derive(Deserialize)]
struct TokenQuery {
    user: String,
}

async fn token(
    State(st): State<Arc<AppState>>,
    Query(q): Query<TokenQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    if !is_uuid(&q.user) {
        return Err((StatusCode::BAD_REQUEST, "user must be a uuid".into()));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = Claims { sub: q.user, aud: st.audience.clone(), iat: now, exp: now + 3600 };
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some(KID.into());
    let token = encode(&header, &claims, &st.enc)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(serde_json::json!({
        "token": token,
        "endpoint": st.audience,
        "expires_at": claims.exp,
    })))
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

#[derive(Deserialize)]
struct Batch {
    batch: Vec<Op>,
}

#[derive(Deserialize)]
struct Op {
    op: String,
    table: String,
    id: String,
    data: Option<serde_json::Map<String, serde_json::Value>>,
}

async fn upload(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Batch>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let bad = |m: String| (StatusCode::UNPROCESSABLE_ENTITY, m);

    // The token proves who the author is.
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or((StatusCode::UNAUTHORIZED, "missing bearer token".into()))?;
    let mut v = Validation::new(Algorithm::HS256);
    v.set_audience(&[&st.audience]);
    let user = decode::<Claims>(bearer, &st.dec, &v)
        .map_err(|e| (StatusCode::UNAUTHORIZED, e.to_string()))?
        .claims
        .sub;

    let n = body.batch.len();
    let (mut ids, mut authors, mut dialogs, mut types, mut datas, mut times) =
        (vec![], vec![], vec![], vec![], vec![], vec![]);
    for op in body.batch {
        if op.table != "exp_sync_records" {
            return Err(bad(format!("unknown table {}", op.table)));
        }
        if op.op != "PUT" {
            return Err(bad(format!("records are append-only, got {}", op.op)));
        }
        let d = op.data.unwrap_or_default();
        let s = |k: &str| d.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let author = s("author_id").ok_or_else(|| bad("author_id missing".into()))?;
        if author != user {
            return Err((StatusCode::FORBIDDEN, "author_id does not match token".into()));
        }
        ids.push(op.id);
        authors.push(author);
        dialogs.push(s("dialog_id"));
        types.push(s("type").ok_or_else(|| bad("type missing".into()))?);
        datas.push(s("data").unwrap_or_else(|| "{}".into()));
        times.push(s("created_at").ok_or_else(|| bad("created_at missing".into()))?);
    }

    let db = st.pool.get().await.map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;
    // One statement per batch. Resending is harmless.
    let inserted = db
        .execute(
            "INSERT INTO public.exp_sync_records (id, author_id, dialog_id, type, data, created_at)
             SELECT * FROM unnest($1::text[]::uuid[], $2::text[]::uuid[], $3::text[]::uuid[],
                                  $4::text[], $5::text[]::jsonb[], $6::text[]::timestamptz[])
             ON CONFLICT (id) DO NOTHING",
            &[&ids, &authors, &dialogs, &types, &datas, &times],
        )
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, format!("{e:?}")))?;
    tracing::info!("upload: {n} ops, {inserted} new rows");
    Ok(Json(serde_json::json!({ "received": n, "inserted": inserted })))
}
