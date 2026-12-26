//! What follows a failed connect attempt, and the texts that tell the user about it. Kept free
//! of UI so the rules are tested on their own.

use carapace_core::config::model::AuthMethod;
use carapace_core::error::CommandError;
use carapace_core::resolve::Place;
use carapace_core::secrets::MAX_SECRET_UTF16_UNITS;
use carapace_core::ssh::{Target, TargetAuth};
use gpui_kit::SharedString;

use crate::i18n::{t, tf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    Password,
    Passphrase,
}

/// A credential prompt: which secret, and whether the last one was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretPrompt {
    pub kind: SecretKind,
    pub refused: bool,
}

/// The hop of a route a prompt is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopContext {
    pub place: Place,
    /// The host the user asked for.
    pub target: String,
    /// The jump host right before this hop.
    pub previous: Option<String>,
}

impl HopContext {
    pub fn line(&self) -> SharedString {
        match &self.previous {
            Some(jump) if self.place.n == self.place.total => tf(
                "jumpHost.promptTarget",
                "For {host}, reached through {jump}.",
                &[("host", &self.target), ("jump", jump)],
            ),
            _ => tf(
                "jumpHost.promptJump",
                "For jump host {jump} ({n} of {total}), on the way to {host}.",
                &[
                    ("jump", &self.place.name),
                    ("n", &self.place.n.to_string()),
                    ("total", &self.place.total.to_string()),
                    ("host", &self.target),
                ],
            ),
        }
    }
}

/// A connect error with the hop it happened at.
pub fn stopped_at(place: &Place, err: &CommandError) -> String {
    tf(
        "jumpHost.failedAt",
        "Stopped at {hop} ({n} of {total}): {error}",
        &[
            ("hop", &place.name),
            ("n", &place.n.to_string()),
            ("total", &place.total.to_string()),
            ("error", &sentence(&crate::i18n::error_text(err))),
        ],
    )
    .to_string()
}

/// Why a hop of a route does not resolve.
pub fn unresolved(place: &Place, err: &CommandError) -> String {
    match missing_names(err) {
        Some(names) => tf(
            "jumpHost.missingVariables",
            "{hop} uses variables with no value: {names}",
            &[("hop", &place.name), ("names", &names.join(", "))],
        )
        .to_string(),
        None => stopped_at(place, err),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Ask for the secret, then connect again with it.
    Ask(SecretPrompt),
    /// The stored host key changed: the user may replace it, then the connect runs again.
    ConfirmReplace,
    /// Tell the user why it failed.
    Notify,
}

/// After a failed attempt with `code` on a host using `auth` (`None`: the host is gone).
/// A password host is asked again after any refused password, a key host after a wrong
/// passphrase, whether the refused secret was typed or stored; an agent host never.
pub fn after_failure(auth: Option<&AuthMethod>, code: &str, key_changed: bool) -> Next {
    if code == "host_key_changed" && key_changed {
        return Next::ConfirmReplace;
    }
    let prompt = match (auth, code) {
        (Some(AuthMethod::Password { .. }), "secret_required" | "auth_failed") => SecretPrompt {
            kind: SecretKind::Password,
            refused: code == "auth_failed",
        },
        (Some(AuthMethod::Key { .. }), "secret_required" | "invalid_passphrase") => SecretPrompt {
            kind: SecretKind::Passphrase,
            refused: code == "invalid_passphrase",
        },
        _ => return Next::Notify,
    };
    Next::Ask(prompt)
}

impl SecretPrompt {
    pub fn title(&self) -> SharedString {
        match self.kind {
            SecretKind::Password => t("credentialDialog.title.password", "Password"),
            SecretKind::Passphrase => t("credentialDialog.title.passphrase", "Key passphrase"),
        }
    }

    pub fn field(&self) -> SharedString {
        match self.kind {
            SecretKind::Password => t("credentialDialog.field.password", "Password"),
            SecretKind::Passphrase => t("credentialDialog.field.passphrase", "Passphrase"),
        }
    }

    pub fn error(&self) -> Option<SharedString> {
        match (self.refused, self.kind) {
            (false, _) => None,
            (true, SecretKind::Password) => Some(t(
                "credentialDialog.error.rejected",
                "The server rejected the password. Try again.",
            )),
            (true, SecretKind::Passphrase) => Some(t(
                "credentialDialog.error.wrongPassphrase",
                "Wrong passphrase. Try again.",
            )),
        }
    }

    /// The field's error for `value`, if any; the value itself never appears in it.
    pub fn validate(&self, value: &str) -> Option<SharedString> {
        let label = self.field();
        if value.is_empty() {
            return Some(tf(
                "projectTree.validation.required",
                "{label} is required",
                &[("label", &label)],
            ));
        }
        if value.encode_utf16().count() > MAX_SECRET_UTF16_UNITS {
            let max = MAX_SECRET_UTF16_UNITS.to_string();
            return Some(tf(
                "projectTree.validation.maxLength",
                "{label} must be at most {max} characters",
                &[("label", &label), ("max", &max)],
            ));
        }
        None
    }
}

/// What a secret unlocks, as shown in the prompt: `user@host:port` for a password, the key
/// path for a passphrase.
pub fn subject(kind: SecretKind, target: &Target) -> String {
    match (kind, &target.auth) {
        (SecretKind::Passphrase, TargetAuth::Key { key_path, .. }) => key_path.clone(),
        _ => format!("{}@{}:{}", target.username, target.hostname, target.port),
    }
}

/// An error text with its full stop. The start is left as it is: `i18n::error_text` already
/// capitalized what is not a host name or another value.
pub fn sentence(message: &str) -> String {
    let mut out = message.trim().to_owned();
    if !out.ends_with(['.', '!', '?', '。', '！', '？']) {
        let chinese = out.ends_with(|c| matches!(c, '\u{4e00}'..='\u{9fff}'));
        out.push(if chinese { '。' } else { '.' });
    }
    out
}

/// The step that usually fixes an error with `code`.
fn next_step(code: &str) -> SharedString {
    match code {
        "not_found" => t(
            "common.error.next.not_found",
            "It may have been deleted or moved. Refresh and try again.",
        ),
        "invalid_input" => t(
            "common.error.next.invalid_input",
            "Check the values and try again.",
        ),
        "io" => t(
            "common.error.next.io",
            "Check that the disk is available and not full, then try again.",
        ),
        "host_key_rejected" => t(
            "common.error.next.host_key_rejected",
            "Connect again and accept the key if you trust this host.",
        ),
        "auth_failed" => t(
            "common.error.next.auth_failed",
            "Check the username and the key or password of the host.",
        ),
        "timeout" => t(
            "common.error.next.timeout",
            "Check that the host is reachable, then try again.",
        ),
        "network" => t(
            "common.error.next.network",
            "Check the hostname, the port and your network, then connect again.",
        ),
        "host_key_changed" => t(
            "common.error.next.host_key_changed",
            "Confirm the new key with the server administrator before replacing it.",
        ),
        "host_key_revoked" => t(
            "common.error.next.host_key_revoked",
            "Contact the server administrator.",
        ),
        "secret_required" => t(
            "common.error.next.secret_required",
            "Enter the password or passphrase when asked, or set its secret variable.",
        ),
        "invalid_passphrase" => t(
            "common.error.next.invalid_passphrase",
            "Type the passphrase again.",
        ),
        "keychain_unavailable" => t(
            "common.error.next.keychain_unavailable",
            "Unlock or enable the system keychain, then try again.",
        ),
        "busy" => t("common.error.next.busy", "Wait a moment and try again."),
        "jump_unreachable" => t(
            "common.error.next.network",
            "Check the hostname, the port and your network, then connect again.",
        ),
        "jump_ended" => t(
            "common.error.next.timeout",
            "Check that the host is reachable, then try again.",
        ),
        "missing_variables" => t(
            "common.error.next.missing_variables",
            "Define them in the global or project variables.",
        ),
        // Their messages already say what to do.
        "jump_prohibited" | "jump_missing" | "jump_loop" | "jump_too_long" | "jump_changed" => {
            SharedString::default()
        }
        _ => t(
            "common.error.next.unknown",
            "Try again. Restart the app if it keeps happening.",
        ),
    }
}

/// The notification text of an error: its message as a sentence, then the next step.
pub fn error_text(err: &CommandError) -> String {
    if err.code == "unknown" || err.message.trim().is_empty() {
        return format!(
            "{} {}",
            t(
                "common.error.unexpected",
                "Something unexpected went wrong."
            ),
            next_step("unknown")
        );
    }
    let text = sentence(&crate::i18n::error_text(err));
    // It says to connect again; its code is the one of a deleted host, which it is not.
    if err.key == Some("errors.ssh.hostChanged") {
        return text;
    }
    format!("{text} {}", next_step(err.code))
        .trim_end()
        .to_owned()
}

/// The variable names a `missing_variables` error lists, comma separated.
pub fn missing_names(err: &CommandError) -> Option<Vec<String>> {
    if err.code != "missing_variables" || err.key != Some("errors.config.missingVariables") {
        return None;
    }
    let names = err.params.get("names")?.as_str()?;
    let list: Vec<String> = names
        .split(',')
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

/// Title and body of the notification for missing variables, naming the environment the
/// host was resolved in when there is one.
pub fn missing_text(names: &[String], environment: Option<&str>) -> (SharedString, SharedString) {
    let joined = names.join(", ");
    let count = names.len().to_string();
    match environment {
        Some(env) => (
            tf(
                "environments.missing.titleIn",
                "Missing variables in {env}",
                &[("env", env)],
            ),
            tf(
                "environments.missing.bodyIn",
                "{names} {count, plural, one {is} other {are}} not defined in {env}, the project or global variables.",
                &[("names", &joined), ("count", &count), ("env", env)],
            ),
        ),
        None => (
            t("hostConnection.missingVariables", "Missing variables"),
            tf(
                "common.error.missingVariables",
                "{names}: {count, plural, one {define it} other {define them}} in the global or project variables.",
                &[("names", &joined), ("count", &count)],
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn password() -> AuthMethod {
        AuthMethod::Password { password: None }
    }

    fn key() -> AuthMethod {
        AuthMethod::Key {
            key_path: "~/.ssh/${key}".into(),
            passphrase: None,
        }
    }

    fn ask(kind: SecretKind, refused: bool) -> Next {
        Next::Ask(SecretPrompt { kind, refused })
    }

    #[test]
    fn a_password_host_is_asked_on_missing_or_refused_password() {
        let auth = password();
        assert_eq!(
            after_failure(Some(&auth), "secret_required", false),
            ask(SecretKind::Password, false)
        );
        assert_eq!(
            after_failure(Some(&auth), "auth_failed", false),
            ask(SecretKind::Password, true)
        );
        assert_eq!(
            after_failure(Some(&auth), "invalid_passphrase", false),
            Next::Notify
        );
        assert_eq!(after_failure(Some(&auth), "timeout", false), Next::Notify);
    }

    #[test]
    fn a_key_host_is_asked_on_missing_or_wrong_passphrase_only() {
        let auth = key();
        assert_eq!(
            after_failure(Some(&auth), "secret_required", false),
            ask(SecretKind::Passphrase, false)
        );
        assert_eq!(
            after_failure(Some(&auth), "invalid_passphrase", false),
            ask(SecretKind::Passphrase, true)
        );
        assert_eq!(
            after_failure(Some(&auth), "auth_failed", false),
            Next::Notify
        );
    }

    #[test]
    fn an_agent_or_unknown_host_is_never_asked() {
        assert_eq!(
            after_failure(Some(&AuthMethod::Agent), "secret_required", false),
            Next::Notify
        );
        assert_eq!(after_failure(None, "secret_required", false), Next::Notify);
    }

    #[test]
    fn a_changed_key_is_offered_for_replacement_only_with_its_details() {
        let auth = password();
        assert_eq!(
            after_failure(Some(&auth), "host_key_changed", true),
            Next::ConfirmReplace
        );
        assert_eq!(
            after_failure(Some(&auth), "host_key_changed", false),
            Next::Notify
        );
        assert_eq!(
            after_failure(Some(&auth), "host_key_rejected", true),
            Next::Notify
        );
    }

    #[test]
    fn prompts_name_the_refusal() {
        let p = SecretPrompt {
            kind: SecretKind::Passphrase,
            refused: false,
        };
        assert_eq!(p.title(), "Key passphrase");
        assert_eq!(p.error(), None);
        let p = SecretPrompt {
            kind: SecretKind::Password,
            refused: true,
        };
        assert_eq!(
            p.error().as_deref(),
            Some("The server rejected the password. Try again.")
        );
    }

    #[test]
    fn the_secret_must_be_present_and_bounded() {
        let p = SecretPrompt {
            kind: SecretKind::Password,
            refused: false,
        };
        assert_eq!(p.validate("").as_deref(), Some("Password is required"));
        assert_eq!(p.validate("s3cret"), None);
        let long = "a".repeat(MAX_SECRET_UTF16_UNITS + 1);
        let error = p.validate(&long).unwrap();
        assert!(error.contains("at most"));
        assert!(!error.contains(&long));
    }

    #[test]
    fn a_prompt_shows_what_the_secret_unlocks() {
        let target = Target {
            connection_id: "h1".into(),
            host_id: "h1".into(),
            project_id: None,
            environment_id: None,
            saved: None,
            hostname: "10.0.0.1".into(),
            port: 2222,
            username: "me".into(),
            auth: TargetAuth::Key {
                key_path: "/home/me/deploy".into(),
                passphrase: None,
                registered: vec![],
            },
            route: vec![],
        };
        assert_eq!(subject(SecretKind::Password, &target), "me@10.0.0.1:2222");
        assert_eq!(subject(SecretKind::Passphrase, &target), "/home/me/deploy");
    }

    #[test]
    fn a_message_that_says_what_to_do_has_no_next_step() {
        let err = CommandError::from(carapace_core::ssh::SshError::JumpChanged {
            jump: "bastion".into(),
        });
        assert_eq!(error_text(&err), sentence(&crate::i18n::error_text(&err)));
    }

    #[test]
    fn error_text_is_a_sentence_and_a_next_step() {
        let err = CommandError::new("timeout", "connection timed out");
        assert_eq!(
            error_text(&err),
            "Connection timed out. Check that the host is reachable, then try again."
        );
        let err = CommandError::new("unknown", "");
        assert!(error_text(&err).starts_with("Something unexpected went wrong."));
    }

    #[test]
    fn missing_variables_name_the_environment() {
        let names = vec!["db_host".to_owned()];
        let (title, body) = missing_text(&names, Some("Prod"));
        assert_eq!(title, "Missing variables in Prod");
        assert_eq!(
            body,
            "db_host is not defined in Prod, the project or global variables."
        );
        let names = vec!["host".to_owned(), "port".to_owned()];
        let (title, body) = missing_text(&names, None);
        assert_eq!(title, "Missing variables");
        assert_eq!(
            body,
            "host, port: define them in the global or project variables."
        );
    }

    fn hop(name: &str, n: usize, previous: Option<&str>) -> HopContext {
        HopContext {
            place: Place {
                name: name.into(),
                n,
                total: 3,
            },
            target: "db-1".into(),
            previous: previous.map(Into::into),
        }
    }

    #[test]
    fn a_prompt_names_the_hop_it_is_for() {
        assert_eq!(
            hop("bastion", 1, None).line(),
            "For jump host bastion (1 of 3), on the way to db-1."
        );
        assert_eq!(
            hop("app-gw", 2, Some("bastion")).line(),
            "For jump host app-gw (2 of 3), on the way to db-1."
        );
        assert_eq!(
            hop("db-1", 3, Some("app-gw")).line(),
            "For db-1, reached through app-gw."
        );
    }

    #[test]
    fn an_unresolved_hop_names_its_missing_variables() {
        let place = hop("app-gw", 2, None).place;
        let mut err = CommandError::new("missing_variables", "missing variables: ip, user");
        err.key = Some("errors.config.missingVariables");
        err.params.insert("names".into(), "ip, user".into());
        let text = unresolved(&place, &err);
        assert_eq!(text, "app-gw uses variables with no value: ip, user");
        let shown = error_text(&CommandError::new(err.code, text));
        assert!(
            shown.ends_with("ip, user. Define them in the global or project variables."),
            "{shown}"
        );
        let err = CommandError::new("host_unreachable", "no route");
        assert!(unresolved(&place, &err).starts_with("Stopped at app-gw (2 of 3): "));
    }

    #[test]
    fn a_sentence_ends_with_the_full_stop_of_its_script() {
        assert_eq!(sentence("Timed out"), "Timed out.");
        assert_eq!(sentence("Really?"), "Really?");
        assert_eq!(sentence("文字清晰易读"), "文字清晰易读。");
        assert_eq!(sentence("已连接。"), "已连接。");
    }

    #[test]
    fn a_host_edited_while_connecting_is_not_called_deleted() {
        let mut err = CommandError::new("not_found", "web-1 changed while connecting");
        assert!(error_text(&err).contains("deleted or moved"));
        err.key = Some("errors.ssh.hostChanged");
        assert!(!error_text(&err).contains("deleted or moved"));
    }

    #[test]
    fn long_lists_of_hosts_are_cut() {
        let names: Vec<String> = (1..=7).map(|n| format!("h{n}")).collect();
        assert_eq!(super::super::name_list(&names[..2]), "h1, h2");
        assert_eq!(
            super::super::name_list(&names),
            "h1, h2, h3, h4, h5 and 2 more"
        );
    }
}
