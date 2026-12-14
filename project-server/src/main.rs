//! OpenECraft project server: stores projects for several users. Every page and
//! the project-wide data are locked separately, so users work at the same time on
//! different pages of a project. Runs independently of the editor.
//!
//! ```text
//! openecraft-project-server --bind 0.0.0.0:8091 --data projects --token <secret>
//! openecraft-project-server --config project-server.toml
//! ```
//!
//! `--config` reads the settings of the options from a TOML file (`settings`,
//! `project-server.example.toml`); options on the command line win.
//!
//! Without `--token` (or `OPENECRAFT_PROJECT_TOKEN`), user accounts and directories
//! everyone who reaches the server can open and change its projects. Users sign in
//! with a local account or with a directory (Active Directory, LDAP) of the access
//! settings (`--access`, default `access.json` in the data directory). Their rights per
//! project come from their built-in role and the grants to them and their groups;
//! `--admin-user` creates the first administrator.
//!
//! `--web` (or `OPENECRAFT_PROJECT_WEB`) serves a web page: the projects the user may
//! see, read only (pages, devices), and the administration of the users, the access
//! rights and the directories (`web`).

mod cloudflare;
mod history;
#[cfg(test)]
mod load;
mod locking;
mod routes;
mod sessions;
mod settings;
mod store;
mod users;
mod views;
mod web;

use crate::store::ProjectStore as _;
use clap::Parser;
use openecraft_auth::external::ExternalAuth;
use std::sync::{Arc, Mutex};

#[tokio::main]
async fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = match settings::Settings::new(settings::Args::parse()) {
        Ok(s) => s,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(1);
        }
    };
    let store = match store::Store::open(&args.data) {
        Ok(s) => s,
        Err(e) => {
            log::error!("cannot open project directory: {e}");
            std::process::exit(1);
        }
    };
    log::info!("{} projects loaded from {}", store.len(), args.data.display());
    let mut users = match users::Users::open(&args.data) {
        Ok(u) => u,
        Err(e) => {
            log::error!("cannot read the user accounts: {e}");
            std::process::exit(1);
        }
    };
    if let Some(name) = args.admin_user {
        let password = std::env::var("OPENECRAFT_PROJECT_ADMIN_PASSWORD").unwrap_or_default();
        if password.is_empty() {
            log::error!("--admin-user needs the password in OPENECRAFT_PROJECT_ADMIN_PASSWORD");
            std::process::exit(1);
        }
        if let Err(e) = users.set_admin(&name, &password).map_err(|e| e.to_string()).and_then(|_| users.save().map_err(|e| e.to_string())) {
            log::error!("cannot store the administrator: {e}");
            std::process::exit(1);
        }
        log::info!("administrator {name} set");
    }
    let access = match openecraft_auth::AccessFile::open(&args.access, Default::default()) {
        Ok(a) => a,
        Err(e) => {
            log::error!("cannot read the access settings: {e}");
            std::process::exit(1);
        }
    };
    if let Some(cf) = &access.config.cloudflare_access {
        log::info!("sign-in with Cloudflare Access ({}, users as {}:…)", cf.issuer(), cf.id);
        if !args.bind.ip().is_loopback() {
            log::warn!("Cloudflare Access is set up but the server listens on {}: clients reaching it directly sign in with its own accounts only", args.bind);
        }
    }
    if let Some(oidc) = &access.config.oidc {
        log::info!("sign-in with OpenID Connect ({}, users as {}:…)", oidc.issuer(), oidc.id);
    }
    for d in &access.config.directories {
        log::info!("sign-in with directory {} ({})", d.id, d.url);
    }
    for p in &args.trusted_proxies {
        log::info!("client addresses of requests from {p} are taken from CF-Connecting-IP / X-Forwarded-For");
    }
    let token = args.token;
    if openecraft_auth::server_config::secret_on_command_line(std::env::args(), "--token") {
        log::warn!("--token on the command line can be read by other users of this machine: use OPENECRAFT_PROJECT_TOKEN or the configuration file");
    }
    let external: Option<Arc<dyn ExternalAuth>> = access.config.external_auth();
    if token.is_none() && users.accounts.is_empty() && access.config.directories.is_empty() && external.is_none() {
        log::warn!("no access token, user accounts or directories: everyone who reaches the server can change its projects");
    }
    let history = match history::History::open(&args.data) {
        Ok(h) => h,
        Err(e) => {
            log::error!("cannot read the history of the sessions: {e}");
            std::process::exit(1);
        }
    };
    let server = routes::Server { store: Box::new(store), sessions: sessions::Sessions::with_history(history), views: Default::default() };
    let auth = routes::Auth { users, access, throttle: Default::default() };
    let state = routes::AppState { server: Arc::new(Mutex::new(server)), auth: Arc::new(Mutex::new(auth)), token, web: args.web, legal: Arc::new(args.legal), external, trusted_proxies: openecraft_auth::TrustedProxies(args.trusted_proxies) };
    if let Some(provider) = state.external.clone() {
        tokio::spawn(async move { provider.warm_up().await });
    }
    let listener = match tokio::net::TcpListener::bind(args.bind).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("cannot listen on {}: {e}", args.bind);
            std::process::exit(1);
        }
    };
    let under = args.base_path.as_ref().map(|base| format!(" (also under {base})")).unwrap_or_default();
    log::info!("listening on http://{}{under}{}", args.bind, if args.web { " (web page on)" } else { "" });
    let shutdown = async {
        tokio::signal::ctrl_c().await.ok();
        log::info!("shutting down");
    };
    let app = openecraft_web::base_path::under(args.base_path.as_deref(), routes::router(state)).into_make_service_with_connect_info::<std::net::SocketAddr>();
    if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
        log::error!("server error: {e}");
        std::process::exit(1);
    }
}
