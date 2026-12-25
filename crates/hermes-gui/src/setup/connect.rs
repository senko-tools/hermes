//! The steps of Setup that talk to a server: plain async functions, so tests can call them
//! directly.

use hermes_client_core::address::{AddTarget, HostPort, InviteLink};
use hermes_client_core::proto::models::Invite;
use hermes_client_core::rest::plain_words;
use hermes_client_core::{CertStatus, Core, CoreError, InstanceId};

use super::{Account, NEEDS_CODE, PENDING_DELETION, Probed, Tab};

/// Parses `input`, trusts an invite's `#fp=` for a new host (section 13), probes the server
/// and, for a trusted server, loads the invite preview.
pub async fn probe(core: Core, input: String) -> Result<Probed, String> {
    let target = AddTarget::parse(&input).map_err(|e| e.to_string())?;
    let (host, invite, fingerprint) = match target {
        AddTarget::Address(host) => (host, None, None),
        AddTarget::Invite(InviteLink {
            host,
            code,
            fingerprint,
        }) => (host, Some(code), fingerprint),
    };
    if let Some(fp) = fingerprint {
        core.trust_invite_fingerprint(&host, fp)?;
    }
    let probe = core.probe_instance(&host).await.map_err(|e| match e {
        CoreError::Rest(err) => {
            tracing::info!("no answer from {}: {err}", host.display());
            plain_words(&host, &err)
        }
        e => format!("{}: {e}", host.display()),
    })?;
    let preview = match (&probe.cert, &invite) {
        (CertStatus::Trusted | CertStatus::Pinned, Some(code)) => {
            preview(core, host, code.clone()).await
        }
        _ => None,
    };
    Ok(Probed {
        probe: Box::new(probe),
        invite,
        preview,
    })
}

/// The invite preview; `None` if it cannot be loaded (the invite may still work for joining).
pub async fn preview(core: Core, host: HostPort, code: String) -> Option<Invite> {
    match core.invite_preview(&host, &code).await {
        Ok(invite) => Some(invite),
        Err(err) => {
            tracing::warn!("invite preview: {err}");
            None
        }
    }
}

/// Signs in or creates the account. Signing in with an invite also joins its space.
pub async fn submit(core: Core, account: Account) -> Result<InstanceId, String> {
    let username = account.username.trim();
    let result = match account.tab {
        Tab::Register => {
            core.register_with(
                &account.host,
                username,
                &account.password,
                account.invite.as_deref(),
                account.easy,
                account
                    .email
                    .as_ref()
                    .map(|(a, c)| (a.as_str(), c.as_str())),
            )
            .await
        }
        Tab::SignIn => match core.login(&account.host, username, &account.password).await {
            Ok(inst) => match &account.invite {
                // Already a member, or the invite expired: signing in still worked.
                Some(code) => match core.join_invite(&inst, code).await {
                    Ok(_) | Err(CoreError::Rest(_)) => Ok(inst),
                    Err(e) => Err(e),
                },
                None => Ok(inst),
            },
            Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                if api.code == hermes_client_core::proto::ErrorCode::TwoFactorRequired =>
            {
                return Err(NEEDS_CODE.to_owned());
            }
            Err(CoreError::Rest(hermes_client_core::rest::Error::Api(api)))
                if api.code == hermes_client_core::proto::ErrorCode::AccountPendingDeletion =>
            {
                return Err(format!(
                    "{PENDING_DELETION}{}",
                    api.deletes_at.unwrap_or_default()
                ));
            }
            Err(e) => Err(e),
        },
    };
    result.map_err(|e| e.to_string())
}
