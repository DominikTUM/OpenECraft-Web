//! HTTP routes of the parts server (see `openecraft_parts::api` for the API).

use crate::auth::{hash_password, verify_account_password, Account};
use crate::bundled;
use crate::cloudflare;
use crate::groups;
use crate::storage::{now, Store};
use crate::web;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use openecraft_auth::admin::{self, DirectoryEntry, DirectoryTestRequest};
use openecraft_auth::cloudflare::Verifier;
use openecraft_auth::external::ExternalAuth;
use openecraft_auth::{AccessConfig, AccessFile, ClientIp, Directory, SignInError, Throttle, TrustedProxies};
use openecraft_parts::access::{groups_of, with_groups, Access, Grant, Group, Policy, Right, Settings, Subject, SERVER};
use openecraft_parts::api::error_codes;
use openecraft_parts::api::{
    bearer_token, token_matches, Accessories, ApiError, BundledCatalog, DashboardSettings, DirectoryTest, ExportInfo, ImportResult, Installed, Login, PartList,
    PartQuery, PartsExport, Registration, ServerInfo, Session, UserEntry, UserUpdate, API_PREFIX, SERVER_VERSION_HEADER, Compact, Compacted, HistoryRetention,
};
use openecraft_parts::dashboard::Dashboard;
use openecraft_parts::portal::{catalog_scope, content_type, scopes, AttachmentKind, Catalog, HistoryEntry, PartsRight, Role, SearchResult, User};
use openecraft_parts::{import, to_csv, Part};
use serde::Deserialize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;
use tower_http::cors::{Any, CorsLayer};

/// Name of the user of the administrator token.
pub const ADMIN: &str = "admin";
/// Name of the server in [`ServerInfo`] and in its exports.
pub const SERVER_NAME: &str = "OpenECraft parts server";

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<Mutex<Store>>,
    /// Administrator token (`--token`). Without it, user accounts and directories
    /// the server is read-only.
    pub token: Option<String>,
    /// Directories, roles and grants (`--access`). Always locked after `store`.
    pub access: Arc<Mutex<AccessFile<PartsRight>>>,
    /// Failed sign-ins per user name.
    pub throttle: Arc<Mutex<Throttle>>,
    /// Registration of users fixed by the start options (`--registration`); `None`: as
    /// the access settings say.
    pub registration: Option<bool>,
    /// Registrations per client.
    pub registrations: Arc<Mutex<Throttle>>,
    /// Dashboard shown or hidden by the start options (`--dashboard`); `None`: as the
    /// access settings say.
    pub dashboard: Option<bool>,
    /// The legal notice of the operator, shown by the web page.
    pub legal: Arc<openecraft_parts::legal::LegalNotice>,
    /// Checks the tokens of an identity provider outside the server (Cloudflare Access: `cloudflare_access` of the access settings).
    pub external: Option<Arc<dyn ExternalAuth>>,
    /// Reverse proxies whose headers name the client (`--trusted-proxy`).
    pub trusted_proxies: TrustedProxies,
    /// Set while a compaction runs (`POST /compact`): only one at a time.
    pub compacting: Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    pub fn with_legal(self, legal: openecraft_parts::legal::LegalNotice) -> AppState {
        AppState { legal: Arc::new(legal), ..self }
    }

    pub fn new(store: Store, token: Option<String>, access: AccessFile<PartsRight>) -> AppState {
        let external: Option<Arc<dyn ExternalAuth>> = access.config.cloudflare_access.clone().map(|c| Arc::new(Verifier::new(c)) as Arc<dyn ExternalAuth>);
        AppState {
            store: Arc::new(Mutex::new(store)),
            token,
            access: Arc::new(Mutex::new(access)),
            throttle: Arc::default(),
            registration: None,
            registrations: Arc::default(),
            dashboard: None,
            compacting: Arc::default(),
            legal: Arc::default(),
            external,
            trusted_proxies: TrustedProxies::default(),
        }
    }

    /// Checks the tokens of Cloudflare Access with this verifier (keys without network).
    #[cfg(test)]
    pub fn with_cloudflare(self, verifier: Verifier) -> AppState {
        AppState { external: Some(Arc::new(verifier)), ..self }
    }

    pub fn with_trusted_proxies(self, proxies: Vec<std::net::IpAddr>) -> AppState {
        AppState { trusted_proxies: TrustedProxies(proxies), ..self }
    }

    pub fn with_registration(self, fixed: Option<bool>) -> AppState {
        AppState { registration: fixed, ..self }
    }

    pub fn with_dashboard(self, fixed: Option<bool>) -> AppState {
        AppState { dashboard: fixed, ..self }
    }

    /// True if users may register themselves now.
    fn registration_open(&self) -> bool {
        self.registration.unwrap_or_else(|| access_file(self).config.registration)
    }

    /// True if the web page shows the dashboard.
    fn dashboard_shown(&self) -> bool {
        self.dashboard.unwrap_or_else(|| access_file(self).config.dashboard)
    }
}

/// Access settings of a parts server without a file: anonymous requests may read.
pub fn default_access() -> openecraft_auth::AccessConfig<PartsRight> {
    openecraft_auth::AccessConfig { policy: Policy { anonymous: Role::Reader.name().into(), ..Default::default() }, ..Default::default() }
}

/// An error answer: status, message and the kind of the error where the status does not tell it (`code` of
/// [`ApiError`]).
pub struct AppError {
    pub status: StatusCode,
    pub message: String,
    code: Option<&'static str>,
}

impl AppError {
    pub fn new(status: StatusCode, message: String) -> AppError {
        AppError { status, message, code: None }
    }

    /// The error of the kind `code` (`openecraft_parts::api::error_codes`).
    fn code(mut self, code: &'static str) -> AppError {
        self.code = Some(code);
        self
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.status, Json(ApiError { error: self.message, code: self.code.map(String::from) })).into_response()
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        log::error!("storage error: {e}");
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("storage error: {e}"))
    }
}

fn bad(msg: impl Into<String>) -> AppError {
    AppError::new(StatusCode::BAD_REQUEST, msg.into())
}

fn not_found(msg: impl Into<String>) -> AppError {
    AppError::new(StatusCode::NOT_FOUND, msg.into())
}

fn forbidden(msg: impl Into<String>) -> AppError {
    AppError::new(StatusCode::FORBIDDEN, msg.into())
}

type Result<T> = std::result::Result<T, AppError>;

/// Largest body of a request anybody may send (sign-in, search).
const SMALL_BODY: usize = 64 * 1024;

pub fn router(state: AppState) -> Router {
    let api = |path: &str| format!("{API_PREFIX}{path}");
    Router::new()
        .route("/", get(web::index))
        .route("/portal.js", get(web::script))
        .route("/admin.js", get(web::admin_script))
        .route("/edit.js", get(web::edit_script))
        .route("/dashboard.js", get(web::dashboard_script))
        .route(&api("/texts"), get(web::texts))
        .merge(openecraft_web::routes())
        .merge(openecraft_web::legal_route(state.legal.clone()))
        .route(&api("/info"), get(info))
        .route(&api("/parts"), get(list))
        .route(&api("/search"), post(search).layer(DefaultBodyLimit::max(SMALL_BODY)))
        .route(&api("/parts/{number}"), get(get_part).put(put_part).delete(delete_part))
        .route(&api("/parts/{number}/accessories"), get(accessories))
        .route(&api("/parts/{number}/history"), get(history))
        .route(&api("/parts/{number}/history/{revision}"), get(history_part))
        .route(&api("/parts/{number}/attachments"), post(attach))
        .route(&api("/parts/{number}/attachments/{id}"), delete(detach))
        .route(&api("/files/{id}"), get(file))
        .route(&api("/import"), post(import_parts))
        .route(&api("/export.csv"), get(export_csv))
        .route(&api("/export.json"), get(export_json))
        .route(&api("/backup"), get(backup))
        .route(&api("/compact"), post(compact).layer(DefaultBodyLimit::max(SMALL_BODY)))
        .route(&api("/catalogs"), get(catalogs))
        .route(&api("/catalogs/{id}"), get(get_catalog).put(put_catalog).delete(delete_catalog))
        .route(&api("/catalogs/{id}/grants"), get(catalog_grants).put(set_catalog_grants))
        .route(&api("/catalogs/{id}/logo"), get(catalog_logo).put(put_catalog_logo).delete(delete_catalog_logo))
        .route(&api("/groups"), get(list_groups))
        .route(&api("/groups/{name}"), axum::routing::put(put_group).delete(delete_group))
        .route(&api("/directories"), get(directories))
        .route(&api("/directories/{id}"), axum::routing::put(put_directory).delete(delete_directory))
        .route(&api("/directories/{id}/test"), post(test_directory))
        .route(&api("/dashboard"), get(dashboard))
        .route(&api("/dashboard/settings"), get(dashboard_settings).put(set_dashboard_settings))
        .route(&api("/libraries/{name}"), get(get_library).put(put_library))
        .route(&api("/login"), post(login).layer(DefaultBodyLimit::max(SMALL_BODY)))
        .route(&api("/logout"), post(logout))
        .route(&api("/register"), post(register).layer(DefaultBodyLimit::max(SMALL_BODY)))
        .route(&api("/registration"), get(registration).put(set_registration))
        .route(&api("/favorites"), get(favorites).put(set_favorites))
        .route(&api("/users"), get(users))
        .route(&api("/users/{name}"), axum::routing::put(put_user).delete(delete_user))
        .route(&api("/users/{name}/sessions"), delete(end_sessions))
        .route(&api("/users/{name}/approval"), post(approve_user))
        .route(&api("/bundled"), get(bundled_catalogs))
        .route(&api("/bundled/{id}"), post(install_bundled))
        .route(&api("/access"), get(access).put(save_access))
        .layer(DefaultBodyLimit::max(openecraft_parts::api::MAX_BODY))
        .layer(axum::middleware::from_fn_with_state(openecraft_parts::api::MAX_BODY, openecraft_auth::announced_size))
        .layer(axum::middleware::from_fn_with_state(state.clone(), signed_in_changes))
        .layer(axum::middleware::from_fn_with_state(state.external.clone(), openecraft_auth::external::check))
        .layer(axum::Extension(state.trusted_proxies.clone()))
        .layer(axum::middleware::map_response(openecraft_auth::json_errors))
        .layer(axum::middleware::map_response(openecraft_auth::security_headers))
        .layer(cors())
        .with_state(state)
}

/// Changes need a signed-in user, checked before their body is read: nobody else
/// makes the server read and parse large bodies.
async fn signed_in_changes(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let open = [Method::GET, Method::HEAD, Method::OPTIONS].contains(req.method())
        || ["/login", "/logout", "/search", "/register"].iter().any(|p| req.uri().path() == format!("{API_PREFIX}{p}"));
    if !open {
        if let Err(e) = user(&state, req.headers()) {
            return e.into_response();
        }
    }
    next.run(req).await
}

/// Any origin may call the API (e.g. the web app): authentication uses bearer
/// tokens, not cookies. `Authorization` must be listed explicitly – browsers do not
/// cover it with the `*` wildcard.
fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::PUT, Method::POST, Method::DELETE])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE, header::IF_NONE_MATCH])
}

pub(crate) fn store(state: &AppState) -> MutexGuard<'_, Store> {
    state.store.lock().unwrap_or_else(|e| e.into_inner())
}

fn throttle(state: &AppState) -> MutexGuard<'_, Throttle> {
    state.throttle.lock().unwrap_or_else(|e| e.into_inner())
}

fn access_file(state: &AppState) -> MutexGuard<'_, AccessFile<PartsRight>> {
    state.access.lock().unwrap_or_else(|e| e.into_inner())
}

fn presented(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(bearer_token).filter(|t| !t.is_empty())
}

/// Who makes a request and what they may do.
struct Caller {
    /// The signed-in user; the administrator token is the user `admin`.
    user: Option<User>,
    access: Access<PartsRight>,
    /// A token was sent that is neither the administrator token nor a session.
    unknown_token: bool,
}

/// The caller of a request: the administrator token, a session, the user of a token
/// of Cloudflare Access or an anonymous caller (an unknown token is marked: reading
/// with it fails).
fn caller(state: &AppState, headers: &HeaderMap) -> Caller {
    let token = presented(headers);
    if token.is_some_and(|p| state.token.as_deref().is_some_and(|t| token_matches(p, t))) {
        return Caller { user: Some(User { name: ADMIN.into(), role: Role::Admin, ..Default::default() }), access: Access::full(), unknown_token: false };
    }
    let user = token.and_then(|t| store(state).session(t).map(|a| a.user.clone()));
    let access_user = openecraft_auth::external::access_user(headers);
    let user = user.or_else(|| access_user.as_ref().and_then(|id| cloudflare::user(state, id)));
    let file = access_file(state);
    match user {
        Some(u) => Caller { access: access_of(&file.config, &u), user: Some(groups::shown(&u, &file.config.groups)), unknown_token: false },
        None => Caller { user: None, access: file.config.policy.anonymous_access(), unknown_token: token.is_some() || access_user.is_some() },
    }
}

/// What a user may do: their role, the grants to them and to their groups (with the
/// groups defined on the server) and what requests without sign-in may.
fn access_of(config: &AccessConfig<PartsRight>, user: &User) -> Access<PartsRight> {
    let policy = &config.policy;
    policy.access(&with_groups(user.identity(), &config.groups), &user.grants()).with(policy.anonymous_access())
}

fn wrong_token() -> AppError {
    AppError::new(StatusCode::UNAUTHORIZED, "missing or wrong access token".into())
}

/// True if anybody can change the database.
fn writable(state: &AppState, store: &Store) -> bool {
    state.token.is_some() || state.external.is_some() || !store.accounts().is_empty() || !access_file(state).config.directories.is_empty()
}

/// The signed in user (any role) and their rights.
fn user(state: &AppState, headers: &HeaderMap) -> Result<(User, Access<PartsRight>)> {
    let c = caller(state, headers);
    if let Some(u) = c.user {
        return Ok((u, c.access));
    }
    if !writable(state, &store(state)) {
        return Err(forbidden("server is read-only (start it with --token to allow changes)"));
    }
    Err(wrong_token())
}

/// The signed in user if they have the right on the manufacturer's data.
fn with_right(state: &AppState, headers: &HeaderMap, right: PartsRight, manufacturer: &str) -> Result<(User, Access<PartsRight>)> {
    let (u, access) = user(state, headers)?;
    need(&u, &access, right, manufacturer)?;
    Ok((u, access))
}

fn need(user: &User, access: &Access<PartsRight>, right: PartsRight, manufacturer: &str) -> Result<()> {
    if access.allows(manufacturer.trim(), right) {
        Ok(())
    } else if right.server_wide() {
        Err(forbidden(format!("user '{}' is not allowed to do this", user.name)))
    } else if user.role == Role::Manufacturer && !access.anywhere(right) {
        Err(forbidden(format!("user '{}' may only change data of manufacturer '{}'", user.name, user.manufacturer)))
    } else {
        Err(forbidden(format!("user '{}' lacks the right '{}' for manufacturer '{}'", user.name, right.name(), manufacturer.trim())))
    }
}

/// The right on a part or a catalog: by its manufacturer or by its catalog.
fn need_on(user: &User, access: &Access<PartsRight>, right: PartsRight, manufacturer: &str, catalog: &str) -> Result<()> {
    let scopes = scopes(manufacturer, catalog);
    if access.allows_on(&scopes.iter().map(String::as_str).collect::<Vec<_>>(), right) {
        Ok(())
    } else if catalog.trim().is_empty() {
        need(user, access, right, manufacturer)
    } else {
        Err(forbidden(format!("user '{}' lacks the right '{}' for manufacturer '{}' and catalog '{}'", user.name, right.name(), manufacturer.trim(), catalog.trim())))
    }
}

/// Reading needs the right to read: anonymous requests have it unless the policy
/// takes it away (`anonymous` role).
fn reader(state: &AppState, headers: &HeaderMap) -> Result<()> {
    let c = caller(state, headers);
    // A wrong or expired token is an error, not an anonymous request.
    if c.unknown_token {
        return Err(wrong_token());
    }
    if c.access.allows(SERVER, PartsRight::Read) {
        Ok(())
    } else if c.user.is_none() {
        Err(AppError::new(StatusCode::UNAUTHORIZED, "sign in to read the parts".into()))
    } else {
        Err(forbidden("you may not read the parts"))
    }
}

async fn info(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<ServerInfo>> {
    let Caller { user, access, unknown_token } = caller(&state, &headers);
    if unknown_token {
        return Err(wrong_token());
    }
    let store = store(&state);
    Ok(Json(ServerInfo {
        name: SERVER_NAME.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        parts: store.count()?,
        revision: store.revision,
        writable: writable(&state, &store),
        catalogs: store.catalogs()?.len(),
        storage: store.kind().into(),
        user,
        access,
        registration: state.registration_open(),
        dashboard: state.dashboard_shown(),
    }))
}

async fn list(State(state): State<AppState>, headers: HeaderMap, Query(query): Query<PartQuery>) -> Result<Json<PartList>> {
    reader(&state, &headers)?;
    let store = store(&state);
    let (total, parts) = store.list(&query)?;
    Ok(Json(PartList { revision: store.revision, total, offset: query.offset.unwrap_or(0), parts }))
}

async fn search(State(state): State<AppState>, headers: HeaderMap, Json(query): Json<PartQuery>) -> Result<Json<SearchResult>> {
    reader(&state, &headers)?;
    Ok(Json(store(&state).search(&query)?))
}

/// Longest part number.
const MAX_NUMBER_LEN: usize = 128;
/// Longest short text of a part (type number, manufacturer, groups, ...).
const MAX_FIELD_LEN: usize = 256;
/// Longest long text of a part (description, note, technical data, ...).
const MAX_TEXT_LEN: usize = 20_000;

/// A part number may not be empty, start or end with blanks, hold control characters
/// or be longer than [`MAX_NUMBER_LEN`].
fn check_number(number: &str) -> Result<()> {
    if number.trim().is_empty() {
        return Err(bad("part number must not be empty"));
    }
    if number.trim() != number || number.chars().any(char::is_control) {
        return Err(bad(format!("part number '{}' must not start or end with blanks", number.escape_debug())));
    }
    if number.chars().count() > MAX_NUMBER_LEN {
        let start: String = number.chars().take(20).collect();
        return Err(bad(format!("part number '{start}...' is longer than {MAX_NUMBER_LEN} characters")));
    }
    Ok(())
}

/// The number and the texts of a part must not exceed their lengths.
fn check_part(part: &Part) -> Result<()> {
    check_number(&part.number)?;
    let short = [
        ("type number", &part.type_number),
        ("order number", &part.order_number),
        ("manufacturer", &part.manufacturer),
        ("supplier", &part.supplier),
        ("product group", &part.group),
        ("product subgroup", &part.subgroup),
        ("identifier", &part.identifier),
        ("currency", &part.currency),
        ("quantity unit", &part.quantity_unit),
        ("voltage", &part.voltage),
        ("current", &part.current),
        ("power", &part.power),
        ("mounting", &part.mounting),
        ("catalog", &part.catalog),
        ("successor", &part.successor),
    ];
    let long = [("description", &part.description), ("note", &part.note), ("technical data", &part.tech_data), ("certificates", &part.certificates), ("datasheet", &part.datasheet)];
    for (max, fields) in [(MAX_FIELD_LEN, &short[..]), (MAX_TEXT_LEN, &long[..])] {
        if let Some((name, _)) = fields.iter().find(|(_, v)| v.chars().count() > max) {
            return Err(bad(format!("the {name} of part '{}' is longer than {max} characters", part.number)));
        }
    }
    openecraft_parts::check_links(&part.links).map_err(|e| bad(format!("part '{}': {e}", part.number)))
}

/// The catalog a part names must exist; a part may only be put into a catalog the
/// user may add parts to (that of a manufacturer they may change), unless it is in
/// it already (`old`).
fn check_catalog(store: &Store, user: &User, access: &Access<PartsRight>, part: &Part, old: Option<&Part>) -> Result<()> {
    let name = part.catalog.trim();
    if name.is_empty() {
        return Ok(());
    }
    let Some(catalog) = store.catalog(name)? else {
        return Err(bad(format!("catalog '{name}' of part '{}' not found: create the catalog first", part.number)));
    };
    let unchanged = old.is_some_and(|o| o.catalog.trim().eq_ignore_ascii_case(name));
    let scopes = scopes(&catalog.manufacturer, &catalog.id);
    if !unchanged && !access.allows_on(&scopes.iter().map(String::as_str).collect::<Vec<_>>(), PartsRight::EditParts) {
        return Err(forbidden(format!("user '{}' may not add parts to catalog '{name}'", user.name)));
    }
    Ok(())
}

/// A new part must not differ from an existing one only in case.
fn check_new_number(store: &Store, number: &str) -> Result<()> {
    if store.get(number)?.is_none() {
        if let Some(other) = store.other_case(number)? {
            return Err(AppError::new(StatusCode::CONFLICT, format!("part '{other}' already exists")).code(error_codes::NAME_CONFLICT));
        }
    }
    Ok(())
}

fn part_of(store: &Store, number: &str) -> Result<Part> {
    store.get(number)?.ok_or_else(|| not_found(format!("part '{number}' not found")))
}

async fn get_part(State(state): State<AppState>, headers: HeaderMap, Path(number): Path<String>) -> Result<Json<Part>> {
    reader(&state, &headers)?;
    part_of(&store(&state), &number).map(Json)
}

async fn put_part(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(number): Path<String>,
    Json(mut part): Json<Part>,
) -> Result<(StatusCode, Json<Part>)> {
    let (user, access) = user(&state, &headers)?;
    check_number(&number)?;
    if part.number.is_empty() {
        part.number = number.clone();
    }
    if part.number != number {
        return Err(bad("part number in URL and body differ"));
    }
    if part.successor == part.number {
        return Err(bad("a part cannot be its own successor"));
    }
    check_part(&part)?;
    let mut store = store(&state);
    let old = store.get(&number)?;
    // `If-None-Match: *`: only a new part (the web page's *New part*).
    let only_new = headers.get(header::IF_NONE_MATCH).is_some_and(|v| v.as_bytes() == b"*");
    if only_new && old.is_some() {
        return Err(AppError::new(StatusCode::CONFLICT, format!("part '{number}' already exists")).code(error_codes::NAME_CONFLICT));
    }
    check_catalog(&store, &user, &access, &part, old.as_ref())?;
    need_on(&user, &access, PartsRight::EditParts, &part.manufacturer, &part.catalog)?;
    if let Some(old) = &old {
        need_on(&user, &access, PartsRight::EditParts, &old.manufacturer, &old.catalog)?;
    }
    check_new_number(&store, &number)?;
    if !part.successor.is_empty() && store.get(&part.successor)?.is_none() {
        return Err(bad(format!("successor '{}' not found", part.successor)));
    }
    let (stored, created) = store.put_parts(&user.name, vec![part])?.pop().expect("one part");
    log::info!("{} part {number} ({})", if created { "created" } else { "updated" }, user.name);
    Ok((if created { StatusCode::CREATED } else { StatusCode::OK }, Json(stored)))
}

async fn delete_part(State(state): State<AppState>, headers: HeaderMap, Path(number): Path<String>) -> Result<StatusCode> {
    let (user, access) = user(&state, &headers)?;
    let mut store = store(&state);
    let old = part_of(&store, &number)?;
    need_on(&user, &access, PartsRight::DeleteParts, &old.manufacturer, &old.catalog)?;
    store.delete(&user.name, &number)?;
    log::info!("deleted part {number} ({})", user.name);
    Ok(StatusCode::NO_CONTENT)
}

async fn accessories(State(state): State<AppState>, headers: HeaderMap, Path(number): Path<String>) -> Result<Json<Accessories>> {
    reader(&state, &headers)?;
    let store = store(&state);
    let part = part_of(&store, &number)?;
    Ok(Json(store.accessories(&part)?))
}

async fn history(State(state): State<AppState>, headers: HeaderMap, Path(number): Path<String>) -> Result<Json<Vec<HistoryEntry>>> {
    reader(&state, &headers)?;
    let store = store(&state);
    let history = store.history(&number)?;
    if history.is_empty() && store.get(&number)?.is_none() {
        return Err(not_found(format!("part '{number}' not found")));
    }
    Ok(Json(history))
}

async fn history_part(State(state): State<AppState>, headers: HeaderMap, Path((number, revision)): Path<(String, u64)>) -> Result<Json<Part>> {
    reader(&state, &headers)?;
    store(&state).history_part(&number, revision)?.map(Json).ok_or_else(|| not_found(format!("no version {revision} of part '{number}'")))
}

#[derive(Deserialize)]
struct AttachQuery {
    name: String,
    kind: Option<AttachmentKind>,
}

/// File name without folders.
fn file_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim()
}

async fn attach(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(number): Path<String>,
    Query(q): Query<AttachQuery>,
    body: Bytes,
) -> Result<Json<Part>> {
    let (user, access) = user(&state, &headers)?;
    let name = file_name(&q.name);
    if name.is_empty() {
        return Err(bad("the file needs a name"));
    }
    if body.is_empty() {
        return Err(bad("the file is empty"));
    }
    let mut store = store(&state);
    let old = part_of(&store, &number)?;
    need_on(&user, &access, PartsRight::EditParts, &old.manufacturer, &old.catalog)?;
    let part = store.attach(&user.name, &number, name, q.kind, body.to_vec())?.ok_or_else(|| not_found(format!("part '{number}' not found")))?;
    log::info!("attached {name} to part {number} ({})", user.name);
    Ok(Json(part))
}

async fn detach(State(state): State<AppState>, headers: HeaderMap, Path((number, id)): Path<(String, String)>) -> Result<Json<Part>> {
    let (user, access) = user(&state, &headers)?;
    let mut store = store(&state);
    let old = part_of(&store, &number)?;
    need_on(&user, &access, PartsRight::EditParts, &old.manufacturer, &old.catalog)?;
    store.detach(&user.name, &number, &id)?.map(Json).ok_or_else(|| not_found(format!("part '{number}' has no file '{id}'")))
}

async fn file(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Response> {
    reader(&state, &headers)?;
    let f = store(&state).file(&id)?.ok_or_else(|| not_found(format!("file '{id}' not found")))?;
    let kind = content_type(&f.name);
    let disposition = format!("{}; filename=\"{}\"", if shown_inline(kind) { "inline" } else { "attachment" }, f.name.replace(['"', '\\', '\r', '\n'], "_"));
    let mut resp = ([(header::CONTENT_TYPE, kind.to_string()), (header::CONTENT_DISPOSITION, disposition)], f.data).into_response();
    if kind == "application/pdf" {
        // The PDF viewer of the browser needs its own resources.
        resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static("frame-ancestors 'none'"));
    }
    Ok(resp)
}

/// Files the browser shows instead of saving them: types that cannot run scripts on
/// the server's address (SVG, XML and HTML can).
fn shown_inline(content_type: &str) -> bool {
    matches!(content_type, "application/pdf" | "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "text/plain")
}

/// Body: CSV (header names as in the export), JSON (parts database or part list) or BMEcat.
async fn import_parts(State(state): State<AppState>, headers: HeaderMap, body: String) -> Result<Json<ImportResult>> {
    let (user, access) = user(&state, &headers)?;
    if !access.anywhere(PartsRight::EditParts) {
        return Err(forbidden(format!("user '{}' is not allowed to do this", user.name)));
    }
    let mut parts = import(&body).map_err(|e| bad(format!("invalid parts data: {e}")))?;
    if parts.iter().any(|p| p.number.trim().is_empty()) {
        return Err(bad("every part needs a part number"));
    }
    for p in &parts {
        check_part(p)?;
        if p.successor == p.number {
            return Err(bad(format!("part '{}' cannot be its own successor", p.number)));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    if let Some(dup) = parts.iter().find(|p| !seen.insert(p.number.to_lowercase())) {
        return Err(bad(format!("part '{}' appears more than once in the file", dup.number)));
    }
    let mut store = store(&state);
    let numbers: std::collections::BTreeSet<String> = parts.iter().map(|p| p.number.clone()).collect();
    for p in &mut parts {
        let old = store.get(&p.number)?;
        check_catalog(&store, &user, &access, p, old.as_ref())?;
        need_on(&user, &access, PartsRight::EditParts, &p.manufacturer, &p.catalog)?;
        if let Some(old) = old {
            need_on(&user, &access, PartsRight::EditParts, &old.manufacturer, &old.catalog)?;
            // CSV, BMEcat and EPLAN XML carry no files: the stored ones stay.
            if p.attachments.is_empty() {
                p.attachments = old.attachments;
            }
        }
        check_new_number(&store, &p.number)?;
        if !p.successor.is_empty() && !numbers.contains(&p.successor) && store.get(&p.successor)?.is_none() {
            return Err(bad(format!("successor '{}' of part '{}' not found", p.successor, p.number)));
        }
    }
    let imported = store.put_parts(&user.name, parts)?.len();
    log::info!("imported {imported} parts ({})", user.name);
    Ok(Json(ImportResult { imported, revision: store.revision }))
}

/// Who writes an export: this server, its version and the revision of the database.
fn export_info(store: &Store) -> ExportInfo {
    ExportInfo::new(SERVER_NAME, env!("CARGO_PKG_VERSION"), store.revision, now())
}

/// Headers of an export: its type, its file name and the version of the server.
fn export_headers(content_type: &str, file_name: &str) -> [(header::HeaderName, String); 3] {
    [
        (header::CONTENT_TYPE, content_type.to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file_name}\"")),
        (header::HeaderName::from_static(SERVER_VERSION_HEADER), env!("CARGO_PKG_VERSION").to_string()),
    ]
}

/// All parts, or those the query of the address selects (text, groups, manufacturer,
/// catalog, lifecycle, sort order), after a line with the export information.
async fn export_csv(State(state): State<AppState>, headers: HeaderMap, Query(mut query): Query<PartQuery>) -> Result<impl IntoResponse> {
    reader(&state, &headers)?;
    query.brief = false;
    let store = store(&state);
    let parts = store.list(&query)?.1;
    let csv = format!("{}\r\n{}", export_info(&store).csv_comment(), to_csv(&parts));
    Ok((export_headers("text/csv; charset=utf-8", "parts.csv"), csv))
}

/// The parts of [`export_csv`] as a [`PartsExport`] (with models), as `/import` reads it.
async fn export_json(State(state): State<AppState>, headers: HeaderMap, Query(mut query): Query<PartQuery>) -> Result<impl IntoResponse> {
    reader(&state, &headers)?;
    query.brief = false;
    let store = store(&state);
    let export = PartsExport { export: export_info(&store), parts: store.list(&query)?.1 };
    let json = serde_json::to_vec(&export).map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok((export_headers("application/json", "parts.json"), json))
}

/// Attempts to compact the database while requests go on, before it is compacted in
/// place (blocking them).
const COMPACT_ATTEMPTS: usize = 3;

/// Trims the history of all parts (with the limits of the request or of the server),
/// removes the files nobody uses any more and compacts the database. The copy without
/// free space is made while requests go on; only taking it in place locks the store.
async fn compact(State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes) -> Result<Json<Compacted>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let request: Compact = if body.iter().all(u8::is_ascii_whitespace) { Compact::default() } else { serde_json::from_slice(&body).map_err(|e| bad(e.to_string()))? };
    let running = Compacting::start(&state.compacting).ok_or_else(|| AppError::new(StatusCode::CONFLICT, "a compaction is already running".into()))?;
    let copy = state.clone();
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<Compacted> {
        let _running = running;
        let lock = || store(&copy);
        let (mut result, mut compaction) = {
            let mut store = lock();
            let retention = store.retention();
            let retention = HistoryRetention { keep: request.keep.unwrap_or(retention.keep).max(1), max_age_days: request.max_age_days.or(retention.max_age_days) };
            let size_before = store.size()?;
            let (entries, files) = store.trim_history(retention)?;
            let files = files + store.collect_garbage()?;
            (Compacted { retention, entries, files, size_before, size_after: 0 }, store.compaction())
        };
        let mut attempts = 0;
        while let Some(c) = compaction.take() {
            attempts += 1;
            if let Err(e) = c.copy() {
                c.discard();
                return Err(e);
            }
            let mut store = lock();
            if !store.finish_compaction(c)? {
                if attempts < COMPACT_ATTEMPTS {
                    compaction = store.compaction();
                } else {
                    store.compact()?;
                }
            }
        }
        if attempts == 0 {
            lock().compact()?;
        }
        result.size_after = lock().size()?;
        Ok(result)
    })
    .await
    .map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    log::info!(
        "history trimmed (keep {}, max. {} days): {} entries and {} files removed, {} MB -> {} MB ({})",
        result.retention.keep,
        result.retention.max_age_days.map_or("-".into(), |d| d.to_string()),
        result.entries,
        result.files,
        result.size_before >> 20,
        result.size_after >> 20,
        admin.name
    );
    Ok(Json(result))
}

/// Marks a running compaction until it is dropped, also when the request fails.
struct Compacting(Arc<std::sync::atomic::AtomicBool>);

impl Compacting {
    fn start(flag: &Arc<std::sync::atomic::AtomicBool>) -> Option<Compacting> {
        use std::sync::atomic::Ordering;
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok().map(|_| Compacting(flag.clone()))
    }
}

impl Drop for Compacting {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// The whole database as a SQLite file ([`Store::backup`]).
async fn backup(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let copy = state.clone();
    let (revision, data) = tokio::task::spawn_blocking(move || {
        let store = store(&copy);
        store.backup(&export_info(&store)).map(|data| (store.revision, data))
    })
    .await
    .map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    log::info!("database backup of revision {revision} downloaded ({})", admin.name);
    Ok((export_headers("application/vnd.sqlite3", &format!("parts-db-backup-r{revision}.sqlite")), data).into_response())
}

async fn catalogs(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<Catalog>>> {
    reader(&state, &headers)?;
    Ok(Json(store(&state).catalogs()?))
}

async fn get_catalog(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Catalog>> {
    reader(&state, &headers)?;
    store(&state).catalog(&id)?.map(Json).ok_or_else(|| not_found(format!("catalog '{id}' not found")))
}

async fn put_catalog(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(mut catalog): Json<Catalog>) -> Result<Json<Catalog>> {
    let (user, access) = user(&state, &headers)?;
    if id.trim().is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("a catalog id must not be empty or contain blanks"));
    }
    if catalog.id.is_empty() {
        catalog.id = id.clone();
    }
    if !catalog.id.eq_ignore_ascii_case(&id) {
        return Err(bad("catalog id in URL and body differ"));
    }
    if catalog.name.trim().is_empty() {
        catalog.name = catalog.id.clone();
    }
    openecraft_parts::check_links(&catalog.links).map_err(|e| bad(format!("catalog '{id}': {e}")))?;
    let mut store = store(&state);
    need_on(&user, &access, PartsRight::EditCatalogs, &catalog.manufacturer, &id)?;
    if let Some(old) = store.catalog(&id)? {
        need_on(&user, &access, PartsRight::EditCatalogs, &old.manufacturer, &old.id)?;
        catalog.id = old.id;
    }
    log::info!("saved catalog {id} ({})", user.name);
    Ok(Json(store.put_catalog(catalog)?))
}

async fn get_library(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Result<Response> {
    reader(&state, &headers)?;
    let json = store(&state).library(&name)?.ok_or_else(|| not_found(format!("library '{name}' not found")))?;
    Ok(([(header::CONTENT_TYPE, "application/json")], json).into_response())
}

/// Stores a library; any JSON object, so that the server need not know its format.
async fn put_library(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>, Json(body): Json<serde_json::Value>) -> Result<StatusCode> {
    let (user, _) = with_right(&state, &headers, PartsRight::EditCatalogs, SERVER)?;
    if name.trim().is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(bad("a library name may only contain letters, digits, '_' and '-'"));
    }
    if !body.is_object() {
        return Err(bad("a library must be a JSON object"));
    }
    store(&state).put_library(&name, body.to_string())?;
    log::info!("saved library {name} ({})", user.name);
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_catalog(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode> {
    let (user, access) = user(&state, &headers)?;
    let mut store = store(&state);
    let old = store.catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    need_on(&user, &access, PartsRight::EditCatalogs, &old.manufacturer, &old.id)?;
    if old.parts > 0 {
        return Err(AppError::new(StatusCode::CONFLICT, format!("catalog '{id}' still has {} parts", old.parts)));
    }
    store.delete_catalog(&old.id)?;
    log::info!("deleted catalog {id} ({})", user.name);
    Ok(StatusCode::NO_CONTENT)
}

/// Largest logo of a catalog.
const MAX_LOGO_SIZE: usize = 512 * 1024;

/// Media type of a logo: raster images and SVG (by name, checked against the content).
fn logo_type(name: &str, data: &[u8]) -> Option<&'static str> {
    let kind = content_type(name);
    let text = || String::from_utf8_lossy(&data[..data.len().min(1024)]).trim_start_matches('\u{feff}').trim_start().to_lowercase();
    let ok = match kind {
        "image/png" => data.starts_with(b"\x89PNG"),
        "image/jpeg" => data.starts_with(b"\xff\xd8"),
        "image/gif" => data.starts_with(b"GIF8"),
        "image/webp" => data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        "image/svg+xml" => text().starts_with("<svg") || text().starts_with("<?xml"),
        _ => false,
    };
    ok.then_some(kind)
}

async fn catalog_logo(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Response> {
    reader(&state, &headers)?;
    let store = store(&state);
    let catalog = store.catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    let logo = catalog.logo.ok_or_else(|| not_found(format!("catalog '{id}' has no logo")))?;
    let file = store.file(&logo.id)?.ok_or_else(|| not_found(format!("catalog '{id}' has no logo")))?;
    let mut resp = ([(header::CONTENT_TYPE, content_type(&logo.name).to_string()), (header::CACHE_CONTROL, "max-age=86400".to_string())], file.data).into_response();
    // An SVG opened on its own runs no scripts on the server's address.
    resp.headers_mut().insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"));
    Ok(resp)
}

/// Sets the logo of a catalog (the body; `?name=` gives the type): who may change the
/// catalog may change its logo.
async fn put_catalog_logo(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Query(q): Query<AttachQuery>, body: Bytes) -> Result<Json<Catalog>> {
    let (user, access) = user(&state, &headers)?;
    let name = file_name(&q.name);
    if body.is_empty() {
        return Err(bad("the file is empty"));
    }
    if body.len() > MAX_LOGO_SIZE {
        return Err(AppError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("a logo has at most {} kB", MAX_LOGO_SIZE / 1024)));
    }
    if logo_type(name, &body).is_none() {
        return Err(bad("a logo is a PNG, JPEG, GIF, WebP or SVG image"));
    }
    let mut store = store(&state);
    let old = store.catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    need_on(&user, &access, PartsRight::EditCatalogs, &old.manufacturer, &old.id)?;
    let catalog = store.set_logo(&old.id, Some((name, body.to_vec())))?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    log::info!("logo of catalog {} changed ({})", catalog.id, user.name);
    Ok(Json(catalog))
}

async fn delete_catalog_logo(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Catalog>> {
    let (user, access) = user(&state, &headers)?;
    let mut store = store(&state);
    let old = store.catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    need_on(&user, &access, PartsRight::EditCatalogs, &old.manufacturer, &old.id)?;
    let catalog = store.set_logo(&old.id, None)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    log::info!("logo of catalog {} removed ({})", catalog.id, user.name);
    Ok(Json(catalog))
}

/// The grants on a catalog ([`catalog_scope`]): rights of users and groups on the
/// catalog and its parts, whatever their manufacturer.
async fn catalog_grants(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Vec<Grant>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let catalog = store(&state).catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    Ok(Json(access_file(&state).config.policy.grants_on(&catalog_scope(&catalog.id))))
}

async fn set_catalog_grants(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(grants): Json<Vec<Grant>>) -> Result<Json<Vec<Grant>>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let catalog = store(&state).catalog(&id)?.ok_or_else(|| not_found(format!("catalog '{id}' not found")))?;
    let scope = catalog_scope(&catalog.id);
    let mut file = access_file(&state);
    let mut policy = file.config.policy.clone();
    policy.set_grants_on(&scope, grants);
    file.set_policy(policy).map_err(bad)?;
    log::info!("grants on catalog {} changed ({})", catalog.id, admin.name);
    Ok(Json(file.config.policy.grants_on(&scope)))
}

/// Signs in with a local account or, if the server has none of that name, with its
/// directories; a directory user gets an account (reader, groups, sessions) on the
/// first sign-in.
async fn login(State(state): State<AppState>, ClientIp(client): ClientIp, Json(login): Json<Login>) -> Result<Json<Session>> {
    if let Some(wait) = throttle(&state).wait(&login.name, client, Instant::now()) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, format!("too many failed sign-ins, try again in {wait} s")));
    }
    let refused = || {
        throttle(&state).failed(&login.name, client, Instant::now());
        AppError::new(StatusCode::UNAUTHORIZED, "wrong user name or password".into())
    };
    let local = store(&state).account(login.name.trim()).filter(|a| a.user.provider.is_empty() && login.provider.trim().is_empty()).cloned();
    let directories = !access_file(&state).config.directories.is_empty();
    let account = match local {
        Some(a) if password_matches(&login.password, Some(&a.password)).await => a,
        Some(_) => {
            log::warn!("failed login of '{}'", login.name);
            return Err(refused());
        }
        None if !directories => {
            // As long as a wrong password, so the answer does not tell which names exist.
            password_matches(&login.password, None).await;
            log::warn!("failed login of '{}'", login.name);
            return Err(refused());
        }
        None => {
            let directories = access_file(&state).config.directories.clone();
            let identity = match openecraft_auth::sign_in(&directories, &login.provider, &login.name, &login.password).await {
                Ok(identity) => identity,
                Err(SignInError::Unavailable(e)) => return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, e)),
                Err(_) => {
                    log::warn!("failed login of '{}'", login.name);
                    return Err(refused());
                }
            };
            let mut account = match store(&state).account(&identity.name).cloned() {
                Some(a) if a.user.provider.eq_ignore_ascii_case(&identity.provider) => a,
                Some(_) => return Err(AppError::new(StatusCode::CONFLICT, format!("the name '{}' belongs to another account", identity.name)).code(error_codes::NAME_CONFLICT)),
                None => Account { user: User { name: identity.name.clone(), provider: identity.provider.clone(), ..Default::default() }, ..Default::default() },
            };
            account.user.groups = identity.groups;
            account
        }
    };
    // The account may have changed during the check (another sign-in, a new password,
    // deleted): the session goes on the stored account, not on the copy checked.
    let mut store = store(&state);
    let mut account = match store.account(&account.user.name) {
        Some(now) if now.password == account.password && now.user.provider.eq_ignore_ascii_case(&account.user.provider) => {
            let mut now = now.clone();
            if !now.user.provider.is_empty() {
                now.user.groups = account.user.groups;
            }
            now
        }
        // The first sign-in of a directory user.
        None if !account.user.provider.is_empty() => account,
        _ => {
            drop(store);
            log::warn!("failed login of '{}': the account changed meanwhile", login.name);
            return Err(refused());
        }
    };
    if account.user.pending {
        return Err(forbidden("the account awaits the approval of an administrator"));
    }
    throttle(&state).succeeded(&login.name, client);
    let token = account.start_session();
    let user = account.user.clone();
    store.put_account(account)?;
    drop(store);
    log::info!("{} signed in", user.name);
    let file = access_file(&state);
    let access = access_of(&file.config, &user);
    Ok(Json(Session { token, user: groups::shown(&user, &file.config.groups), access }))
}

/// Checks a password (Argon2) without blocking the other requests.
async fn password_matches(password: &str, hash: Option<&str>) -> bool {
    let (password, hash) = (password.to_string(), hash.map(String::from));
    tokio::task::spawn_blocking(move || verify_account_password(&password, hash.as_deref())).await.unwrap_or(false)
}

/// Name in the throttle of the registrations (per client).
const REGISTRATIONS: &str = "\u{0}register";
/// Longest user name a registration may choose.
const MAX_USER_NAME_LEN: usize = 64;

/// Creates a local reader account, if the registration is open, and signs it in;
/// with approval the account waits for an administrator instead (`202`, no token).
/// Registrations are throttled per client; names that grants of the policy refer to
/// (with wildcards) cannot be taken, so that nobody registers into their rights.
async fn register(State(state): State<AppState>, ClientIp(client): ClientIp, Json(login): Json<Login>) -> Result<(StatusCode, Json<Session>)> {
    if !state.registration_open() {
        return Err(forbidden("registration is not open on this server"));
    }
    let name = login.name.trim().to_string();
    let bad_name = name.is_empty() || name.chars().count() > MAX_USER_NAME_LEN || name.chars().any(|c| c.is_whitespace() || c.is_control());
    if bad_name || name.eq_ignore_ascii_case(ADMIN) {
        return Err(bad(format!("'{name}' cannot be used as a user name")));
    }
    // Email addresses are the names of the users of Cloudflare Access.
    if state.external.is_some() && name.contains('@') {
        return Err(bad(format!("'{name}' is reserved for a user of Cloudflare Access")));
    }
    openecraft_auth::check_password(&login.password).map_err(bad)?;
    let throttle = || state.registrations.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(wait) = throttle().wait(REGISTRATIONS, client, Instant::now()) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, format!("too many registrations, try again in {wait} s")));
    }
    throttle().failed(REGISTRATIONS, client, Instant::now());
    let taken = || AppError::new(StatusCode::CONFLICT, format!("the name '{name}' is taken")).code(error_codes::NAME_CONFLICT);
    let identity = openecraft_parts::access::Identity { name: name.clone(), ..Default::default() };
    let promised = {
        let file = access_file(&state);
        file.config.policy.grants.iter().any(|g| identity.is(&g.subject)) || file.config.groups.iter().any(|g| g.has(&name))
    };
    if promised {
        return Err(taken());
    }
    if store(&state).account(&name).is_some() {
        return Err(taken());
    }
    let password = login.password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let pending = access_file(&state).config.registration_approval;
    let mut account = Account { user: User { name: name.clone(), role: Role::Reader, pending, ..Default::default() }, password: hash, ..Default::default() };
    let token = if pending { String::new() } else { account.start_session() };
    let user = account.user.clone();
    {
        let mut store = store(&state);
        // Registered meanwhile by somebody else.
        if store.account(&name).is_some() {
            return Err(taken());
        }
        store.put_account(account)?;
    }
    if pending {
        log::info!("user {name} registered, awaiting approval");
        return Ok((StatusCode::ACCEPTED, Json(Session { token, user, access: Default::default() })));
    }
    log::info!("user {name} registered");
    let access = access_of(&access_file(&state).config, &user);
    Ok((StatusCode::OK, Json(Session { token, user, access })))
}

/// Lets a registered user sign in.
async fn approve_user(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Result<Json<User>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut store = store(&state);
    let mut account = store.account(&name).cloned().ok_or_else(|| not_found(format!("user '{name}' not found")))?;
    if account.user.pending {
        account.user.pending = false;
        store.put_account(account.clone())?;
        log::info!("approved user {} ({})", account.user.name, admin.name);
    }
    Ok(Json(account.user))
}

async fn registration(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Registration>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    Ok(Json(registration_settings(&state)))
}

fn registration_settings(state: &AppState) -> Registration {
    let approval = access_file(state).config.registration_approval;
    Registration { enabled: state.registration_open(), fixed: state.registration.is_some(), approval }
}

async fn set_registration(State(state): State<AppState>, headers: HeaderMap, Json(r): Json<Registration>) -> Result<Json<Registration>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    if state.registration.is_some_and(|fixed| fixed != r.enabled) {
        return Err(AppError::new(StatusCode::CONFLICT, "the registration is set by the start options of the server (--registration)".into()));
    }
    {
        let mut file = access_file(&state);
        // Fixed by the start options: the stored switch stays as it was.
        let open = if state.registration.is_some() { file.config.registration } else { r.enabled };
        file.set_registration(open, r.approval).map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    log::info!("registration {}, {} approval ({})", if r.enabled { "open" } else { "closed" }, if r.approval { "with" } else { "without" }, admin.name);
    Ok(Json(registration_settings(&state)))
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode> {
    let token = presented(&headers).unwrap_or("").to_string();
    let mut store = store(&state);
    if let Some(mut account) = store.session(&token).cloned() {
        account.end_session(&token);
        store.put_account(account)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn favorites(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<String>>> {
    let (user, _) = with_right(&state, &headers, PartsRight::Read, SERVER)?;
    Ok(Json(store(&state).favorites(&user.name)?))
}

async fn set_favorites(State(state): State<AppState>, headers: HeaderMap, Json(mut numbers): Json<Vec<String>>) -> Result<Json<Vec<String>>> {
    let (user, _) = with_right(&state, &headers, PartsRight::Read, SERVER)?;
    let mut store = store(&state);
    let mut kept: Vec<String> = Vec::new();
    for n in numbers.drain(..) {
        if !kept.contains(&n) && store.get(&n)?.is_some() {
            kept.push(n);
        }
    }
    store.set_favorites(&user.name, kept.clone())?;
    Ok(Json(kept))
}

/// The defined groups (cloned, so that the access settings are not locked meanwhile).
fn defined_groups(state: &AppState) -> Vec<Group> {
    access_file(state).config.groups.clone()
}

async fn users(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<UserEntry>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let now = openecraft_auth::unix_now();
    let defined = defined_groups(&state);
    let entry = |a: &Account| {
        let alive = || a.sessions.iter().filter(|s| s.alive(now));
        UserEntry {
            user: groups::shown(&a.user, &defined),
            sessions: alive().count(),
            signed_in: alive().map(|s| s.started).max().unwrap_or(0).max(a.access_signed_in),
            local_groups: groups_of(&defined, &a.user.name),
        }
    };
    Ok(Json(store(&state).accounts().iter().map(entry).collect()))
}

/// True if a change (the users `after` under `policy` and `defined` groups) would
/// leave nobody who can manage users where somebody can now (without server token,
/// nobody else could). Administrators by role, grant or group count.
fn loses_admin(state: &AppState, store: &Store, policy: &Policy<PartsRight>, defined: &[Group], after: &[User]) -> bool {
    let admin = |policy: &Policy<PartsRight>, defined: &[Group], u: &User| {
        !u.pending && policy.access(&with_groups(u.identity(), defined), &u.grants()).allows(SERVER, PartsRight::Administer)
    };
    let file = access_file(state);
    let now = &file.config;
    state.token.is_none() && store.accounts().iter().any(|a| admin(&now.policy, &now.groups, &a.user)) && !after.iter().any(|u| admin(policy, defined, u))
}

fn user_list(store: &Store) -> Vec<User> {
    store.accounts().iter().map(|a| a.user.clone()).collect()
}

async fn put_user(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>, Json(update): Json<UserUpdate>) -> Result<Json<User>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) || name.eq_ignore_ascii_case(ADMIN) && state.token.is_some() {
        return Err(bad(format!("'{name}' cannot be used as a user name")));
    }
    if update.role == Role::Manufacturer && update.manufacturer.trim().is_empty() {
        return Err(bad("a manufacturer user needs a manufacturer"));
    }
    let mut store = store(&state);
    let mut account = match store.account(&name) {
        Some(a) => a.clone(),
        None if update.password.is_empty() => return Err(bad("a new user needs a password")),
        None => Account { user: User { name: name.clone(), ..Default::default() }, ..Default::default() },
    };
    if !account.user.provider.is_empty() && !update.password.is_empty() {
        return Err(bad(format!("'{name}' signs in with directory {}, which keeps the password", account.user.provider)));
    }
    account.user.role = update.role;
    account.user.manufacturer = update.manufacturer.trim().to_string();
    let (policy, mut defined) = {
        let file = access_file(&state);
        (file.config.policy.clone(), file.config.groups.clone())
    };
    // The groups: memberships in the defined groups; names of directory groups stay
    // on local accounts (directory users get theirs from the directory).
    let groups_changed = update.groups.is_some();
    if let Some(groups) = update.groups {
        let groups: Vec<String> = groups.into_iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
        defined = groups::set_memberships(&defined, &account.user.name, &groups);
        if account.user.provider.is_empty() {
            account.user.groups = groups.into_iter().filter(|g| groups::is_directory_group(g)).collect();
        }
    }
    let mut after: Vec<User> = user_list(&store).into_iter().filter(|u| !u.name.eq_ignore_ascii_case(&name)).collect();
    after.push(account.user.clone());
    if loses_admin(&state, &store, &policy, &defined, &after) {
        return Err(AppError::new(StatusCode::CONFLICT, "the last administrator cannot be demoted".into()));
    }
    if !update.password.is_empty() {
        openecraft_auth::check_password(&update.password).map_err(bad)?;
        account.password = hash_password(&update.password).map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        account.sessions.clear();
    }
    let user = account.user.clone();
    store.put_account(account)?;
    if groups_changed {
        access_file(&state).set_groups(defined.clone()).map_err(bad)?;
    }
    log::info!("saved user {} ({})", user.name, admin.name);
    Ok(Json(groups::shown(&user, &defined)))
}

async fn delete_user(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Result<StatusCode> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut store = store(&state);
    let account = store.account(&name).cloned().ok_or_else(|| not_found(format!("user '{name}' not found")))?;
    let after: Vec<User> = user_list(&store).into_iter().filter(|u| !u.name.eq_ignore_ascii_case(&account.user.name)).collect();
    let (policy, defined) = {
        let file = access_file(&state);
        (file.config.policy.clone(), file.config.groups.clone())
    };
    if loses_admin(&state, &store, &policy, &defined, &after) {
        return Err(AppError::new(StatusCode::CONFLICT, "the last administrator cannot be deleted".into()));
    }
    store.delete_account(&account.user.name)?;
    // A new user of the name does not inherit the memberships.
    if !groups_of(&defined, &account.user.name).is_empty() {
        access_file(&state).set_groups(groups::without_member(&defined, &account.user.name)).map_err(bad)?;
    }
    log::info!("deleted user {} ({})", account.user.name, admin.name);
    Ok(StatusCode::NO_CONTENT)
}

/// Signs a user out everywhere: ends all their sessions.
async fn end_sessions(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Result<StatusCode> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut store = store(&state);
    let mut account = store.account(&name).cloned().ok_or_else(|| not_found(format!("user '{name}' not found")))?;
    account.sessions.clear();
    let name = account.user.name.clone();
    store.put_account(account)?;
    log::info!("signed out user {name} everywhere ({})", admin.name);
    Ok(StatusCode::NO_CONTENT)
}

/// The catalogs shipped with the server and the version of each on the server.
async fn bundled_catalogs(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<BundledCatalog>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let bundles = bundled::all().map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let store = store(&state);
    let mut list = Vec::new();
    for b in bundles {
        let installed = store.catalog(&b.catalog.id)?.map(|c| c.version).unwrap_or_default();
        let c = b.catalog;
        list.push(BundledCatalog { id: c.id, name: c.name, manufacturer: c.manufacturer, version: c.version, parts: b.parts.len(), installed });
    }
    Ok(Json(list))
}

/// Installs or updates a bundled catalog, as `--install-catalogs` does: parts users
/// changed are kept.
async fn install_bundled(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<Json<Installed>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    if !bundled::ids().iter().any(|i| i.eq_ignore_ascii_case(id.trim())) {
        return Err(not_found(format!("no bundled catalog '{id}'")));
    }
    let bundle = bundled::load(id.trim()).map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let name = bundle.catalog.name.clone();
    let result = store(&state).install(bundle)?;
    log::info!("installed catalog {name}: {} parts added, {} updated, {} kept ({})", result.added, result.updated, result.kept.len(), admin.name);
    Ok(Json(result))
}

async fn access(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Settings<PartsRight>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    Ok(Json(access_file(&state).settings()))
}

async fn save_access(State(state): State<AppState>, headers: HeaderMap, Json(policy): Json<Policy<PartsRight>>) -> Result<Json<Settings<PartsRight>>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    {
        let store = store(&state);
        if loses_admin(&state, &store, &policy, &defined_groups(&state), &user_list(&store)) {
            return Err(AppError::new(StatusCode::CONFLICT, "the access settings would leave nobody who manages users".into()));
        }
    }
    let mut file = access_file(&state);
    file.set_policy(policy).map_err(bad)?;
    log::info!("access settings changed ({})", admin.name);
    Ok(Json(file.settings()))
}

async fn list_groups(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<Group>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    Ok(Json(defined_groups(&state)))
}

/// Stores the groups unless they leave nobody who manages users.
fn save_groups(state: &AppState, defined: Vec<Group>) -> Result<()> {
    {
        let store = store(state);
        let policy = access_file(state).config.policy.clone();
        if loses_admin(state, &store, &policy, &defined, &user_list(&store)) {
            return Err(AppError::new(StatusCode::CONFLICT, "the groups would leave nobody who manages users".into()));
        }
    }
    access_file(state).set_groups(defined).map_err(bad)
}

/// Creates or changes a group (its description and members).
async fn put_group(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>, Json(mut group): Json<Group>) -> Result<Json<Group>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    if group.name.trim().is_empty() {
        group.name = name.clone();
    }
    if !group.name.trim().eq_ignore_ascii_case(name.trim()) {
        return Err(bad("group name in URL and body differ"));
    }
    let mut group = group.normalized().map_err(bad)?;
    let mut defined = defined_groups(&state);
    match defined.iter_mut().find(|g| g.name.eq_ignore_ascii_case(&group.name)) {
        Some(old) => {
            group.name = old.name.clone();
            *old = group.clone();
        }
        None => defined.push(group.clone()),
    }
    save_groups(&state, defined)?;
    log::info!("saved group {} ({})", group.name, admin.name);
    Ok(Json(group))
}

/// Deletes a group and the grants to it.
async fn delete_group(State(state): State<AppState>, headers: HeaderMap, Path(name): Path<String>) -> Result<StatusCode> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut defined = defined_groups(&state);
    let Some(i) = defined.iter().position(|g| g.name.eq_ignore_ascii_case(name.trim())) else {
        return Err(not_found(format!("group '{name}' not found")));
    };
    let group = defined.remove(i);
    let mut policy = access_file(&state).config.policy.clone();
    policy.grants.retain(|g| !matches!(&g.subject, Subject::Group(n) if n.trim().eq_ignore_ascii_case(&group.name)));
    {
        let store = store(&state);
        if loses_admin(&state, &store, &policy, &defined, &user_list(&store)) {
            return Err(AppError::new(StatusCode::CONFLICT, "the groups would leave nobody who manages users".into()));
        }
    }
    let mut file = access_file(&state);
    file.set_policy(policy).map_err(bad)?;
    file.set_groups(defined).map_err(bad)?;
    log::info!("deleted group {} ({})", group.name, admin.name);
    Ok(StatusCode::NO_CONTENT)
}

async fn directories(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Vec<DirectoryEntry>>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    Ok(Json(access_file(&state).config.directories.iter().map(DirectoryEntry::of).collect()))
}

/// Creates or changes a directory users sign in with.
async fn put_directory(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(d): Json<Directory>) -> Result<Json<DirectoryEntry>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut file = access_file(&state);
    let d = admin::directory_of(&file.config.directories, &id, d).map_err(bad)?;
    let list = admin::with_directory(&file.config.directories, d.clone());
    file.set_directories(list).map_err(bad)?;
    log::info!("saved directory {} ({})", d.id, admin.name);
    Ok(Json(DirectoryEntry::of(&d)))
}

/// Removes a directory; its users keep their accounts but cannot sign in.
async fn delete_directory(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> Result<StatusCode> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let mut file = access_file(&state);
    let list = admin::without_directory(&file.config.directories, &id).ok_or_else(|| not_found(format!("directory '{id}' not found")))?;
    file.set_directories(list).map_err(bad)?;
    log::info!("deleted directory {id} ({})", admin.name);
    Ok(StatusCode::NO_CONTENT)
}

/// Tests the settings of a directory (saved or not).
async fn test_directory(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<DirectoryTestRequest>) -> Result<Json<DirectoryTest>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    let d = admin::directory_of(&access_file(&state).config.directories, &id, req.directory).map_err(bad)?;
    Ok(Json(admin::test_directory(&d, &req.name, &req.password).await))
}

/// Figures and distributions of the parts for the dashboard of the web page; the
/// users per role for administrators.
async fn dashboard(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Dashboard>> {
    reader(&state, &headers)?;
    if !state.dashboard_shown() {
        return Err(not_found("the dashboard is switched off"));
    }
    let admin = caller(&state, &headers).access.allows(SERVER, PartsRight::Administer);
    let store = store(&state);
    let mut d = store.dashboard(now())?;
    d.catalogs = store.catalogs()?.len();
    d.revision = store.revision;
    if admin {
        let users = store.accounts();
        d.users = Role::ALL.iter().map(|r| openecraft_parts::portal::FacetValue { value: format!("{r:?}"), count: users.iter().filter(|a| a.user.role == *r).count() }).collect();
    }
    Ok(Json(d))
}

fn dashboard_state(state: &AppState) -> DashboardSettings {
    DashboardSettings { enabled: state.dashboard_shown(), fixed: state.dashboard.is_some() }
}

async fn dashboard_settings(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<DashboardSettings>> {
    with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    Ok(Json(dashboard_state(&state)))
}

async fn set_dashboard_settings(State(state): State<AppState>, headers: HeaderMap, Json(s): Json<DashboardSettings>) -> Result<Json<DashboardSettings>> {
    let (admin, _) = with_right(&state, &headers, PartsRight::Administer, SERVER)?;
    if state.dashboard.is_some_and(|fixed| fixed != s.enabled) {
        return Err(AppError::new(StatusCode::CONFLICT, "the dashboard is set by the start options of the server (--dashboard)".into()));
    }
    if state.dashboard.is_none() {
        access_file(&state).set_dashboard(s.enabled).map_err(|e| AppError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    log::info!("dashboard {} ({})", if s.enabled { "shown" } else { "hidden" }, admin.name);
    Ok(Json(dashboard_state(&state)))
}

#[cfg(test)]
mod tests;
