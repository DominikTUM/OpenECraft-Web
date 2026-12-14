//! Users of Cloudflare Access: `openecraft_auth::cloudflare::check_token` checks the
//! token of Access of every request and passes its user on; [`user`] gives the account
//! of that user, created at the first request like the accounts of directory users and
//! with the groups of the token.

use crate::routes::Auth;
use crate::users::Account;
use openecraft_auth::cloudflare::AccessUser;
use openecraft_core::collab::ProjectUser;

/// The account of the user of Access, created or given the groups of the token; `None`
/// if a local or directory account has the name.
pub fn user(auth: &mut Auth, access_user: &AccessUser) -> Option<ProjectUser> {
    let identity = &access_user.identity;
    let new = match auth.users.find_mut(&identity.name) {
        Some(a) if a.user.provider.eq_ignore_ascii_case(&identity.provider) => {
            if a.user.groups == identity.groups {
                return Some(a.user.clone());
            }
            a.user.groups = identity.groups.clone();
            false
        }
        Some(_) => {
            log::warn!("Cloudflare Access user '{}' has the name of another account", identity.name);
            return None;
        }
        None => {
            let user = ProjectUser { name: identity.name.clone(), provider: identity.provider.clone(), groups: identity.groups.clone(), ..Default::default() };
            auth.users.accounts.push(Account { user, ..Default::default() });
            true
        }
    };
    if let Err(e) = auth.users.save() {
        log::error!("cannot store the account of {}: {e}", identity.name);
    } else if new {
        log::info!("{} signed in with Cloudflare Access", identity.name);
    }
    auth.users.find_mut(&identity.name).map(|a| a.user.clone())
}

#[cfg(test)]
mod tests;
