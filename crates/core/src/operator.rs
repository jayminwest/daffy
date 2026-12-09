//! The operator's uid: the only peer that agentd's and fleetd's control
//! sockets answer (`agentd/channels/cli.md`, `fleetd/supervision.md`). On a
//! VM it is `exedev` (NixOS option `daffy.operatorUser`); elsewhere the
//! daemon's own uid. Both daemons take it as `--operator <user>`.

use crate::Error;

/// The uid of the user `name` (`--operator`), or this process's own uid.
///
/// # Errors
///
/// [`Error::Invalid`] when no user has that name or the lookup fails.
pub fn uid(name: Option<&str>) -> Result<u32, Error> {
    let Some(name) = name else { return Ok(nix::unistd::getuid().as_raw()) };
    match nix::unistd::User::from_name(name) {
        Ok(Some(u)) => Ok(u.uid.as_raw()),
        Ok(None) => Err(Error::Invalid {
            message: format!("--operator {name}: no such user"),
            hint: Some(
                "give the VM's operator user (NixOS option daffy.operatorUser, exedev)".into(),
            ),
        }),
        Err(e) => Err(Error::Invalid {
            message: format!("--operator {name}: cannot look up the user: {e}"),
            hint: Some("check /etc/passwd and NSS".into()),
        }),
    }
}

/// `prog: <message>\nhint: <hint>`: the usage error a daemon prints for a
/// bad `--operator`.
#[must_use]
pub fn usage(prog: &str, e: &Error) -> String {
    match e.hint() {
        Some(hint) => format!("{prog}: {e}\nhint: {hint}"),
        None => format!("{prog}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_name_is_this_process() {
        assert_eq!(uid(None).unwrap(), nix::unistd::getuid().as_raw());
    }

    #[test]
    fn a_known_user_is_its_uid() {
        let me = nix::unistd::User::from_uid(nix::unistd::getuid()).unwrap().unwrap();
        assert_eq!(uid(Some(&me.name)).unwrap(), me.uid.as_raw());
    }

    #[test]
    fn an_unknown_user_is_invalid_with_a_hint() {
        let e = uid(Some("daffy-no-such-user")).unwrap_err();
        assert_eq!(e.code(), "invalid");
        let text = usage("agentd", &e);
        assert!(text.starts_with("agentd: --operator daffy-no-such-user: no such user\nhint: "));
        assert!(text.contains("daffy.operatorUser"), "{text}");
    }
}
