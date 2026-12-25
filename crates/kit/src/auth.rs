//! Login: passwords and sessions that survive a restart.
//!
//! Who may log in is an app's [`Accounts`]: Hearth's are named people.
//! Passwords are stored as Argon2
//! hashes. A session is a random token in an HttpOnly cookie; only its
//! SHA-256 is stored, so the database alone cannot be used to log in.
//!
//! Apps that are not a browser (the Android app, scripts) ask the login for
//! the token itself with `"token": true` and send it back as
//! `Authorization: Bearer <token>`. It is the same session as the cookie:
//! same lifetime, same account, ended the same way.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::{ConnectInfo, State};
use axum::http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::db::Db;
use crate::now;

pub const MIN_PASSWORD: usize = 8;
const SESSION_LIFE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Wrong passwords allowed before logins are refused for `LOCKOUT`.
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);
const HASH_KEY: &str = "password_hash";

/// Work that runs after a password is stored, such as setting the same
/// password elsewhere. An error puts the old one back.
pub type Follow = Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

/// Who may log in.
pub trait Accounts: Send + Sync {
    /// Whether people log in with a name, which changes what the login
    /// says about a wrong password.
    fn named(&self) -> bool {
        false
    }
    fn has_any(&self) -> bool;
    /// The account `name` names, and its hash. An empty name means the
    /// only account, when there is just one.
    fn find(&self, name: &str) -> Option<(String, String)>;
    /// Creates the account `name` with `hash`; an empty name is the app's
    /// default for the first. Returns the account's name.
    fn create(&self, name: &str, hash: &str) -> Result<String, String>;
    /// Replaces an existing account's hash. False when the account is gone,
    /// so a password change never brings back a removed person.
    fn replace(&self, name: &str, hash: &str) -> bool;
    /// Removes an account that was just created, when what follows failed.
    fn forget(&self, _name: &str) {}
    /// Records which account a new session belongs to. False when the
    /// account went away meanwhile; the session is then dropped.
    fn bind_session(&self, _token_hash: &str, _name: &str) -> bool {
        true
    }
    /// The account a live session belongs to. None ends the session, as
    /// when its person was removed.
    fn session_account(&self, _token_hash: &str) -> Option<String> {
        Some(String::new())
    }
    /// Logs out the account's other devices.
    fn end_other_sessions(&self, keep: &str, name: &str);
    /// Runs after a password is stored; an error puts the old hash back.
    fn password_set(&self, _name: String, _password: String) -> Follow {
        Box::pin(async { Ok(()) })
    }
}

/// One admin password, kept in the settings table: the simplest accounts,
/// for the tests.
#[cfg(test)]
struct OneHash(Arc<Db>);

#[cfg(test)]
impl Accounts for OneHash {
    fn has_any(&self) -> bool {
        self.0.get(HASH_KEY).is_some()
    }

    fn find(&self, _name: &str) -> Option<(String, String)> {
        self.0.get(HASH_KEY).map(|hash| (String::new(), hash))
    }

    fn create(&self, name: &str, hash: &str) -> Result<String, String> {
        if self.replace(name, hash) {
            Ok(String::new())
        } else {
            Err("the database could not be written".into())
        }
    }

    fn replace(&self, _name: &str, hash: &str) -> bool {
        self.0.set(HASH_KEY, hash)
    }

    fn end_other_sessions(&self, keep: &str, _name: &str) {
        self.0.drop_other_sessions(keep);
    }
}

/// The Argon2 hash of a password, to store.
pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| format!("cannot hash the password: {e}"))
}

/// Whether `password` is the one `hash` was made from.
pub fn verify_hash(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

/// The legacy single-password setting, for an app that moves it into its
/// own accounts.
pub const LEGACY_HASH_KEY: &str = HASH_KEY;

pub struct Auth {
    db: Arc<Db>,
    accounts: Arc<dyn Accounts>,
    /// Cookies are shared by every port of a host, so each app names its own.
    cookie: &'static str,
    /// Proves that whoever sets the first password can read the server's
    /// console. Not needed from the machine itself.
    setup_code: String,
    failures: Mutex<(u32, Instant)>,
    /// Held while a password is checked. Guesses sent at the same moment
    /// would otherwise all pass the lockout before the first one failed,
    /// and each Argon2 check takes 19 MB.
    checking: tokio::sync::Mutex<()>,
    /// Checked against for a name nobody has, so it takes as long as a
    /// wrong password.
    decoy: String,
}

/// A new secret: 32 random bytes, as hex. Store only its `hash_token`.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What is stored in place of a token, so a copy of the database grants
/// nothing.
pub fn hash_token(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// sha256 as lowercase hex, as `sha256sum` prints it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Auth {
    /// One admin password.
    #[cfg(test)]
    fn new(db: Arc<Db>, cookie: &'static str) -> Auth {
        let accounts = Arc::new(OneHash(db.clone()));
        Auth::with_accounts(db, cookie, accounts)
    }

    pub fn with_accounts(db: Arc<Db>, cookie: &'static str, accounts: Arc<dyn Accounts>) -> Auth {
        Auth {
            db,
            accounts,
            cookie,
            setup_code: format!("{:06}", OsRng.next_u32() % 1_000_000),
            failures: Mutex::new((0, Instant::now())),
            checking: tokio::sync::Mutex::new(()),
            decoy: hash_password("decoy").expect("Argon2 hashes with the default parameters"),
        }
    }

    pub fn has_password(&self) -> bool {
        self.accounts.has_any()
    }

    pub fn setup_code(&self) -> &str {
        &self.setup_code
    }

    /// Takes over a hash written by a version that kept it in a JSON file.
    pub fn import_hash(&self, hash: &str) {
        if !self.has_password() && PasswordHash::new(hash).is_ok() {
            let _ = self.accounts.create("", hash);
        }
    }


    /// The account `name` and `password` log in to. An unknown name costs
    /// the same time as a wrong password, so names cannot be guessed by it.
    fn verify(&self, name: &str, password: &str) -> Option<String> {
        match self.accounts.find(name) {
            Some((account, hash)) => verify_hash(password, &hash).then_some(account),
            None => {
                verify_hash(password, &self.decoy);
                None
            }
        }
    }

    /// A session for `account`, or None when the account went away while
    /// its password was being checked.
    fn new_session(&self, account: &str) -> Option<String> {
        let token = new_token();
        let hash = hash_token(&token);
        self.db
            .add_session(&hash, now() + SESSION_LIFE.as_secs(), now());
        if self.accounts.bind_session(&hash, account) {
            Some(token)
        } else {
            self.db.drop_session(&hash);
            None
        }
    }

    /// The account whose live session these request headers carry.
    fn account<'a>(&self, headers: &'a HeaderMap) -> Option<(&'a str, String)> {
        let token = self.presented_token(headers)?;
        let hash = hash_token(token);
        if !self.db.session_is_live(&hash, now()) {
            return None;
        }
        Some((token, self.accounts.session_account(&hash)?))
    }

    /// Whether these request headers carry a live session.
    pub fn is_authed(&self, headers: &HeaderMap) -> bool {
        self.account(headers).is_some()
    }

    /// What a login says when the password does not match.
    fn mismatch(&self) -> &'static str {
        if self.accounts.named() {
            "That name and password do not match."
        } else {
            "That password is not right."
        }
    }

    /// Seconds left of a lockout, if too many wrong passwords came in.
    fn locked_for(&self) -> Option<u64> {
        let failures = self.failures.lock().unwrap();
        let since = failures.1.elapsed();
        (failures.0 >= MAX_FAILURES && since < LOCKOUT).then(|| (LOCKOUT - since).as_secs().max(1))
    }

    fn note_failure(&self) {
        let mut failures = self.failures.lock().unwrap();
        if failures.1.elapsed() >= LOCKOUT {
            failures.0 = 0;
        }
        failures.0 += 1;
        failures.1 = Instant::now();
    }

    /// Checks a password off the async threads (Argon2 is slow on purpose),
    /// one at a time, counting failures toward the lockout. Returns the
    /// account, or the refusal while logins are locked.
    async fn check(
        self: &Arc<Self>,
        name: String,
        password: String,
    ) -> Result<Option<String>, Response> {
        let _turn = self.checking.lock().await;
        if let Some(seconds) = self.locked_for() {
            return Err(fail(
                StatusCode::TOO_MANY_REQUESTS,
                format!("Too many wrong passwords. Try again in {seconds} seconds."),
            ));
        }
        let auth = self.clone();
        let account = tokio::task::spawn_blocking(move || auth.verify(&name, &password))
            .await
            .ok()
            .flatten();
        if account.is_some() {
            *self.failures.lock().unwrap() = (0, Instant::now());
        } else {
            self.note_failure();
        }
        Ok(account)
    }

    /// The session token a request carries: an `Authorization: Bearer`
    /// header from an app, else the cookie from a browser.
    fn presented_token<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        bearer(headers).or_else(|| self.session_cookie(headers))
    }

    fn session_cookie<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .find_map(|pair| pair.trim().strip_prefix(self.cookie)?.strip_prefix('='))
    }

    /// Refuses a request unless it comes from our own page with a live
    /// session. The Origin check stops another site's page from using the
    /// visitor's cookie.
    pub fn guard(&self, headers: &HeaderMap) -> Result<(), Response> {
        if !same_origin(headers) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        if !self.is_authed(headers) {
            return Err(StatusCode::UNAUTHORIZED.into_response());
        }
        Ok(())
    }

    /// The login endpoints, ready to merge into an app's router.
    pub fn routes(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/api/session", get(session))
            .route("/api/setup", post(setup))
            .route("/api/login", post(login))
            .route("/api/logout", post(logout))
            .route("/api/password", post(change_password))
            .with_state(self.clone())
    }
}

fn cookie(name: &str, token: &str, max_age: u64, headers: &HeaderMap) -> String {
    // Mark it Secure when a proxy says the browser is on HTTPS.
    let https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        == Some("https");
    let secure = if https { "; Secure" } else { "" };
    format!("{name}={token}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}")
}

/// True when a browser request comes from our own page. A page on another
/// site can make the browser send requests here; its Origin gives it away.
/// Requests with no Origin are not from a cross-site page.
///
/// Behind a reverse proxy that sends its own Host, the name the browser
/// used arrives in X-Forwarded-Host. That header is safe to believe here:
/// a page cannot add it to a cross-site request without a preflight this
/// server never grants.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Some((_, origin_host)) = origin.split_once("://") else {
        return false;
    };
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    // A chain of proxies lists the browser's name first.
    let forwarded = text(FORWARDED_HOST).and_then(|hosts| hosts.split(',').next());
    [text(HOST.as_str()), forwarded]
        .into_iter()
        .flatten()
        .any(|host| host.trim() == origin_host)
}

const FORWARDED_HOST: &str = "x-forwarded-host";

/// Headers a reverse proxy adds. Which ones depends on its configuration,
/// so any of them marks a request as relayed.
const PROXY_HEADERS: [&str; 6] = [
    "x-forwarded-for",
    FORWARDED_HOST,
    "x-forwarded-proto",
    "x-real-ip",
    "forwarded",
    "via",
];

/// The machine itself, and not through a proxy running on it. A proxy on
/// this machine also connects from loopback, and would otherwise let anyone
/// who reaches it set the first password without the setup code.
fn is_local(peer: SocketAddr, headers: &HeaderMap) -> bool {
    peer.ip().is_loopback() && !PROXY_HEADERS.iter().any(|name| headers.contains_key(*name))
}

/// The token of an `Authorization: Bearer <token>` header. A browser never
/// adds this header to a request another site makes, so it needs no Origin
/// check of its own.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// A new session as a cookie, and in the body as well when an app asked for
/// the token (`want_token`); a browser page never needs to see it.
fn logged_in(auth: &Auth, headers: &HeaderMap, account: &str, want_token: bool) -> Response {
    let Some(token) = auth.new_session(account) else {
        return fail(StatusCode::UNAUTHORIZED, auth.mismatch());
    };
    let set = cookie(auth.cookie, &token, SESSION_LIFE.as_secs(), headers);
    let body = if want_token {
        json!({ "ok": true, "token": token, "expires_in": SESSION_LIFE.as_secs() })
    } else {
        json!({ "ok": true })
    };
    ([(SET_COOKIE, set)], Json(body)).into_response()
}

// ---- Handlers ------------------------------------------------------------

async fn session(
    State(auth): State<Arc<Auth>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let setup = !auth.has_password();
    Json(json!({
        "setup": setup,
        "needs_code": setup && !is_local(peer, &headers),
        "authed": auth.is_authed(&headers),
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct SetupBody {
    /// The first account's name; empty for the app's default.
    #[serde(default)]
    name: String,
    password: String,
    #[serde(default)]
    code: String,
    /// Return the session token in the reply, for an app that is not a browser.
    #[serde(default)]
    token: bool,
}

async fn setup(
    State(auth): State<Arc<Auth>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SetupBody>,
) -> Response {
    if !same_origin(&headers) {
        return fail(
            StatusCode::FORBIDDEN,
            "This request came from another site.",
        );
    }
    if auth.has_password() {
        return fail(
            StatusCode::CONFLICT,
            "A password is already set. Log in instead.",
        );
    }
    if let Some(seconds) = auth.locked_for() {
        return fail(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many attempts. Try again in {seconds} seconds."),
        );
    }
    if !is_local(peer, &headers) && body.code.trim() != auth.setup_code() {
        auth.note_failure();
        return fail(
            StatusCode::FORBIDDEN,
            format!("That setup code is not right. {} printed it when it started; check its output on the server.", crate::name()),
        );
    }
    if body.password.chars().count() < MIN_PASSWORD {
        return fail(
            StatusCode::BAD_REQUEST,
            format!("Use at least {MIN_PASSWORD} characters."),
        );
    }
    let name = body.name.trim().to_owned();
    let account = match hash_off_thread(body.password.clone())
        .await
        .and_then(|hash| auth.accounts.create(&name, &hash))
    {
        Ok(account) => account,
        // Mostly a name the app does not take.
        Err(message) => {
            return fail(
                StatusCode::BAD_REQUEST,
                format!("The password was not saved: {message}"),
            )
        }
    };
    if let Err(message) = auth
        .accounts
        .password_set(account.clone(), body.password)
        .await
    {
        auth.accounts.forget(&account);
        return fail(
            StatusCode::BAD_GATEWAY,
            format!("The password was not saved, because {message}"),
        );
    }
    logged_in(&auth, &headers, &account, body.token)
}

#[derive(Deserialize)]
pub struct LoginBody {
    /// Empty when there is one account.
    #[serde(default)]
    name: String,
    password: String,
    /// Return the session token in the reply, for an app that is not a browser.
    #[serde(default)]
    token: bool,
}

async fn login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    if !same_origin(&headers) {
        return fail(
            StatusCode::FORBIDDEN,
            "This request came from another site.",
        );
    }
    let account = match auth.check(body.name.trim().to_owned(), body.password).await {
        Ok(account) => account,
        Err(refusal) => return refusal,
    };
    match account {
        Some(account) => logged_in(&auth, &headers, &account, body.token),
        None if auth.accounts.named()
            && body.name.trim().is_empty()
            && auth.accounts.find("").is_none() =>
        {
            fail(
                StatusCode::UNAUTHORIZED,
                "Give your name as well as your password.",
            )
        }
        None => fail(StatusCode::UNAUTHORIZED, auth.mismatch()),
    }
}

#[derive(Deserialize)]
pub struct PasswordBody {
    current: String,
    new: String,
}

/// Changes the password and logs out every other device.
async fn change_password(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(body): Json<PasswordBody>,
) -> Response {
    if !same_origin(&headers) {
        return fail(
            StatusCode::FORBIDDEN,
            "This request came from another site.",
        );
    }
    let Some((token, name)) = auth.account(&headers) else {
        return fail(StatusCode::UNAUTHORIZED, "Log in first.");
    };
    if let Some(seconds) = auth.locked_for() {
        return fail(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Too many wrong passwords. Try again in {seconds} seconds."),
        );
    }
    if body.new.chars().count() < MIN_PASSWORD {
        return fail(
            StatusCode::BAD_REQUEST,
            format!("Use at least {MIN_PASSWORD} characters."),
        );
    }
    let Some((account, old)) = auth.accounts.find(&name) else {
        return fail(StatusCode::UNAUTHORIZED, "Log in first.");
    };
    match auth.check(account.clone(), body.current).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return fail(
                StatusCode::UNAUTHORIZED,
                "The current password is not right.",
            )
        }
        Err(refusal) => return refusal,
    }
    let stored = hash_off_thread(body.new.clone())
        .await
        .and_then(|hash| {
            auth.accounts
                .replace(&account, &hash)
                .then_some(())
                .ok_or_else(|| "the account is gone or the database could not be written".to_owned())
        });
    if let Err(message) = stored {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The password was not saved: {message}"),
        );
    }
    // Both change, or neither does.
    if let Err(message) = auth.accounts.password_set(account.clone(), body.new).await {
        auth.accounts.replace(&account, &old);
        return fail(
            StatusCode::BAD_GATEWAY,
            format!("Neither password was changed, because {message}"),
        );
    }
    auth.accounts
        .end_other_sessions(&hash_token(token), &account);
    Json(json!({ "ok": true })).into_response()
}

/// Hashes off the async threads, since Argon2 is slow on purpose.
async fn hash_off_thread(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| "the server was interrupted".to_owned())?
}

async fn logout(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Response {
    if !same_origin(&headers) {
        return fail(
            StatusCode::FORBIDDEN,
            "This request came from another site.",
        );
    }
    if let Some(token) = auth.presented_token(&headers) {
        auth.db.drop_session(&hash_token(token));
    }
    (
        [(SET_COOKIE, cookie(auth.cookie, "", 0, &headers))],
        Json(json!({ "ok": true })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_a_proxy_relayed_is_not_local() {
        let loopback: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.20:50000".parse().unwrap();
        assert!(is_local(loopback, &HeaderMap::new()));
        assert!(!is_local(lan, &HeaderMap::new()));
        // A proxy on this machine, whichever header it happens to add.
        for name in PROXY_HEADERS {
            let mut headers = HeaderMap::new();
            headers.insert(name, "x".parse().unwrap());
            assert!(!is_local(loopback, &headers), "{name}");
        }
    }
    use axum::http::HeaderValue;

    const COOKIE_NAME: &str = "test_session";

    fn auth() -> Auth {
        Auth::new(
            Arc::new(Db::in_memory(&[crate::base_schema!()])),
            COOKIE_NAME,
        )
    }

    fn with_cookie(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn password_round_trip() {
        let auth = auth();
        assert!(!auth.has_password());
        assert!(auth.verify("", "correct horse").is_none());
        auth.accounts.create("", &hash_password("correct horse").unwrap()).unwrap();
        assert!(auth.verify("", "correct horse").is_some());
        assert!(auth.verify("", "correct horsf").is_none());
        // The hash, not the password, is what is stored.
        let stored = auth.db.get(HASH_KEY).unwrap();
        assert!(stored.starts_with("$argon2") && !stored.contains("correct horse"));
    }

    #[test]
    fn a_legacy_hash_is_imported_once() {
        let old = auth();
        old.accounts.create("", &hash_password("from the json file").unwrap()).unwrap();
        let hash = old.db.get(HASH_KEY).unwrap();
        let new = auth();
        new.import_hash("not a hash");
        assert!(!new.has_password());
        new.import_hash(&hash);
        assert!(new.verify("", "from the json file").is_some());
    }

    #[test]
    fn sessions_are_checked_by_cookie_and_stored_hashed() {
        let auth = auth();
        let token = auth.new_session("").unwrap();
        assert!(auth.is_authed(&with_cookie(&format!("theme=dark; {COOKIE_NAME}={token}"))));
        assert!(!auth.is_authed(&with_cookie(&format!("{COOKIE_NAME}=not-a-session"))));
        assert!(!auth.is_authed(&with_cookie(&format!("other_{COOKIE_NAME}={token}"))));
        assert!(!auth.is_authed(&HeaderMap::new()));
        // The raw token is not what the database holds.
        assert!(!auth.db.session_is_live(&token, now()));
        assert!(auth.db.session_is_live(&hash_token(&token), now()));
    }

    #[test]
    fn a_bearer_token_is_the_same_session_as_the_cookie() {
        let auth = auth();
        let token = auth.new_session("").unwrap();
        let bearer = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, HeaderValue::from_str(value).unwrap());
            headers
        };
        assert!(auth.is_authed(&bearer(&format!("Bearer {token}"))));
        assert!(auth.is_authed(&bearer(&format!("bearer  {token}"))));
        assert!(!auth.is_authed(&bearer("Bearer not-a-session")));
        assert!(!auth.is_authed(&bearer(&format!("Basic {token}"))));
        assert!(!auth.is_authed(&bearer("Bearer ")));
        // A header with a wrong token is not rescued by a good cookie: what
        // the app sent is what is checked.
        let mut both = bearer("Bearer not-a-session");
        both.insert(
            COOKIE,
            HeaderValue::from_str(&format!("{COOKIE_NAME}={token}")).unwrap(),
        );
        assert!(!auth.is_authed(&both));
        auth.db.drop_session(&hash_token(&token));
        assert!(!auth.is_authed(&bearer(&format!("Bearer {token}"))));
    }

    #[test]
    fn the_token_is_in_the_reply_only_when_asked_for() {
        let auth = auth();
        auth.accounts
            .create("", &hash_password("correct horse").unwrap())
            .unwrap();
        let body = |want: bool| {
            let reply = logged_in(&auth, &HeaderMap::new(), "", want);
            assert!(reply.headers().contains_key(SET_COOKIE));
            let bytes = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(axum::body::to_bytes(reply.into_body(), usize::MAX))
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        };
        assert!(body(false).get("token").is_none());
        let with = body(true);
        let token = with["token"].as_str().unwrap();
        assert_eq!(token.len(), 64);
        assert!(auth.db.session_is_live(&hash_token(token), now()));
    }

    #[tokio::test]
    async fn guesses_sent_together_do_not_outrun_the_lockout() {
        let auth = Arc::new(auth());
        auth.accounts
            .create("", &hash_password("the right one").unwrap())
            .unwrap();
        let guesses: Vec<_> = (0..12)
            .map(|i| {
                let auth = auth.clone();
                tokio::spawn(async move { auth.check(String::new(), format!("guess {i}")).await.is_ok() })
            })
            .collect();
        let mut checked = 0;
        for guess in guesses {
            checked += u32::from(guess.await.unwrap());
        }
        assert_eq!(checked, MAX_FAILURES, "the rest are refused unchecked");
    }

    #[test]
    fn lockout_after_repeated_failures() {
        let auth = auth();
        for _ in 0..MAX_FAILURES - 1 {
            auth.note_failure();
        }
        assert!(auth.locked_for().is_none());
        auth.note_failure();
        assert!(auth.locked_for().is_some());
    }

    #[test]
    fn cross_site_requests_are_recognised() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("server.lan:8787"));
        assert!(
            same_origin(&headers),
            "no Origin means not a cross-site page"
        );
        headers.insert(ORIGIN, HeaderValue::from_static("http://server.lan:8787"));
        assert!(same_origin(&headers));
        headers.insert(ORIGIN, HeaderValue::from_static("http://evil.example"));
        assert!(!same_origin(&headers));
        headers.insert(ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin(&headers));
    }

    #[test]
    fn a_proxy_that_sends_its_own_host_is_still_our_page() {
        let mut headers = HeaderMap::new();
        headers.insert(HOST, HeaderValue::from_static("127.0.0.1:8787"));
        headers.insert(ORIGIN, HeaderValue::from_static("https://home.example"));
        assert!(!same_origin(&headers));
        headers.insert(
            FORWARDED_HOST,
            HeaderValue::from_static("home.example, inner.lan"),
        );
        assert!(same_origin(&headers));
        headers.insert(ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!same_origin(&headers));
    }
}
