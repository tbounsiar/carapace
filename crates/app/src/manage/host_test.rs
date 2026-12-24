//! "Test connection" of the host editor: runs the form as typed through the core's test
//! (handshake, host key check, authentication, disconnect) with the test variants of the
//! connect prompts, and turns the outcome into the line the editor shows. A typed secret is
//! used for this test only. Dropping the running task cancels the test.

use std::pin::pin;
use std::sync::Arc;

use carapace_core::config::model::AuthMethod;
use carapace_core::error::CommandError;
use carapace_core::host_test::{Draft, Test};
use carapace_core::resolve::{Leg, Place, RouteFailure};
use carapace_core::ssh::{
    AuthKind, ConnectEvent, Credential, Emit, HostTestResult, SecretSource, TargetAuth,
};
use futures::channel::{mpsc, oneshot};
use futures::future::{Either, LocalBoxFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use gpui_kit::{AsyncWindowContext, SharedString};

use crate::backend::BackendExt;
use crate::connect::prompts::{
    HopContext, SecretKind, SecretPrompt, missing_names, sentence, unresolved,
};
use crate::connect::{HostKeyQuestion, ask_test_host_key, ask_test_secret};
use crate::i18n::{error_text, t, tf};
use crate::model::AppModel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestState {
    Testing,
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestView {
    pub state: TestState,
    pub code: Option<&'static str>,
    pub title: SharedString,
    pub detail: SharedString,
}

/// Where a refused secret came from: typed in the test prompt, a secret variable, or the
/// keychain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Typed,
    Variable,
    Stored,
}

/// One connection of the tested route: `user@host:port`, the key path, how it authenticates.
#[derive(Debug, Clone, PartialEq)]
pub struct Planned {
    pub address: String,
    pub key_path: String,
    pub auth: AuthMethod,
}

pub fn testing_view(address: &str) -> TestView {
    TestView {
        state: TestState::Testing,
        code: None,
        title: tf(
            "hostTest.testing",
            "Testing {address}…",
            &[("address", address)],
        ),
        detail: SharedString::default(),
    }
}

pub fn cancelled_view() -> TestView {
    TestView {
        state: TestState::Cancelled,
        code: None,
        title: t("hostTest.cancelled", "Test cancelled."),
        detail: SharedString::default(),
    }
}

/// A route is tested hop by hop: the line names the one being connected.
fn hop_view(place: &Place) -> TestView {
    TestView {
        title: tf(
            "jumpHost.test.running",
            "Testing {hop} ({n} of {total})…",
            &[
                ("hop", &place.name),
                ("n", &place.n.to_string()),
                ("total", &place.total.to_string()),
            ],
        ),
        ..testing_view("")
    }
}

/// A failure in a route of several hops: which hop, and the ones that worked.
fn failed_at(view: TestView, place: &Place, reached: &[String]) -> TestView {
    if place.total == 1 || view.state != TestState::Failure {
        return view;
    }
    let title = tf(
        "jumpHost.failedAt",
        "Stopped at {hop} ({n} of {total}): {error}",
        &[
            ("hop", &place.name),
            ("n", &place.n.to_string()),
            ("total", &place.total.to_string()),
            ("error", &view.title),
        ],
    );
    let mut detail = view.detail.to_string();
    if !reached.is_empty() {
        let line = tf(
            "jumpHost.test.reached",
            "Reached: {names}",
            &[("names", &reached.join(", "))],
        );
        detail = format!("{detail} {line}").trim().to_owned();
    }
    TestView {
        title,
        detail: detail.into(),
        ..view
    }
}

/// "N ms" under one second, else "N.N s".
pub fn duration(ms: u64) -> SharedString {
    if ms < 1000 {
        return tf(
            "hostTest.duration.ms",
            "{value} ms",
            &[("value", &ms.to_string())],
        );
    }
    let value = format!("{:.1}", (ms as f64 / 100.).round() / 10.);
    tf("hostTest.duration.s", "{value} s", &[("value", &value)])
}

fn reference(auth: &AuthMethod) -> String {
    match auth {
        AuthMethod::Password { password } => password.clone().unwrap_or_default(),
        AuthMethod::Key { passphrase, .. } => passphrase.clone().unwrap_or_default(),
        AuthMethod::Agent => String::new(),
    }
}

fn auth_text(result: &HostTestResult, auth: &AuthMethod) -> SharedString {
    let source = result.secret_source;
    let r = reference(auth);
    match (result.auth_kind, source) {
        (AuthKind::Agent, _) => t("hostTest.auth.agent", "SSH agent"),
        (AuthKind::Password, Some(SecretSource::Typed)) => t(
            "hostTest.auth.passwordTyped",
            "Password (typed for this test)",
        ),
        (AuthKind::Password, Some(SecretSource::Variable)) => tf(
            "hostTest.auth.passwordFrom",
            "Password from {ref}",
            &[("ref", &r)],
        ),
        (AuthKind::Password, Some(_)) => t(
            "hostTest.auth.passwordSaved",
            "Password saved in the keychain",
        ),
        (AuthKind::Password, None) => t("hostTest.auth.password", "Password"),
        (AuthKind::Key, Some(SecretSource::Typed)) => t(
            "hostTest.auth.keyTyped",
            "Private key file, passphrase typed for this test",
        ),
        (AuthKind::Key, Some(SecretSource::Variable)) => tf(
            "hostTest.auth.keyFrom",
            "Private key file, passphrase from {ref}",
            &[("ref", &r)],
        ),
        (AuthKind::Key, Some(_)) => t(
            "hostTest.auth.keySaved",
            "Private key file, saved passphrase",
        ),
        (AuthKind::Key, None) => t("hostTest.auth.key", "Private key file"),
    }
}

/// `route`: the names of the hops, the host last.
pub fn success_view(
    result: &HostTestResult,
    auth: &AuthMethod,
    environment: Option<&str>,
    route: &[String],
) -> TestView {
    let mut detail = format!(
        "{} · {}",
        auth_text(result, auth),
        duration(result.duration_ms)
    );
    if let Some(env) = environment {
        detail.push_str(&format!(" · {env}"));
    }
    TestView {
        state: TestState::Success,
        code: None,
        title: if route.len() > 1 {
            tf(
                "jumpHost.test.success",
                "Connected as {address} through {route}",
                &[
                    ("address", &result.address),
                    ("route", &route[..route.len() - 1].join(" → ")),
                ],
            )
        } else {
            tf(
                "hostTest.connectedAs",
                "Connected as {address}",
                &[("address", &result.address)],
            )
        },
        detail: detail.into(),
    }
}

fn origin_text(password: bool, from: Origin, auth: &AuthMethod) -> String {
    let r = reference(auth);
    let text = match (password, from) {
        (_, Origin::Typed) => return String::new(),
        (true, Origin::Variable) => tf(
            "hostTest.origin.passwordVariable",
            "The password came from {ref}.",
            &[("ref", &r)],
        ),
        (true, Origin::Stored) => t(
            "hostTest.origin.passwordStored",
            "The password came from the keychain.",
        ),
        (false, Origin::Variable) => tf(
            "hostTest.origin.passphraseVariable",
            "The passphrase came from {ref}.",
            &[("ref", &r)],
        ),
        (false, Origin::Stored) => t(
            "hostTest.origin.passphraseStored",
            "The passphrase came from the keychain.",
        ),
    };
    format!("{text} ")
}

fn failure(code: &'static str, title: SharedString, detail: impl Into<SharedString>) -> TestView {
    TestView {
        state: TestState::Failure,
        code: Some(code),
        title,
        detail: detail.into(),
    }
}

pub fn failure_view(
    err: &CommandError,
    from: Origin,
    auth: &AuthMethod,
    planned: &Planned,
) -> TestView {
    let (user, host_port) = match planned.address.rsplit_once('@') {
        Some((u, h)) => (u.to_owned(), h.to_owned()),
        None => (String::new(), planned.address.clone()),
    };
    let message = error_text(err);
    let detail = if message.trim().is_empty() {
        String::new()
    } else {
        format!("{} ", sentence(&message))
    };
    let host = [("host", host_port.as_str())];
    let path = [("path", planned.key_path.as_str())];
    let code = err.code;
    let is_key = matches!(auth, AuthMethod::Key { .. });
    match code {
        "network" => {
            return failure(
                code,
                tf(
                    "hostTest.failure.network.title",
                    "Could not reach {host}",
                    &host,
                ),
                tf(
                    "hostTest.failure.network.detail",
                    "{detail}Check the hostname, the port and your network.",
                    &[("detail", &detail)],
                ),
            );
        }
        "timeout" => {
            return failure(
                code,
                tf(
                    "hostTest.failure.timeout.title",
                    "No answer from {host}",
                    &host,
                ),
                t(
                    "hostTest.failure.timeout.detail",
                    "The server did not respond within 15 seconds. Check the hostname, the port, a VPN or a firewall.",
                ),
            );
        }
        "auth_failed" => {
            return match auth {
                AuthMethod::Password { .. } => failure(
                    code,
                    t(
                        "hostTest.failure.passwordRejected.title",
                        "The server rejected the password",
                    ),
                    format!(
                        "{}{}",
                        origin_text(true, from, auth),
                        t(
                            "hostTest.failure.passwordRejected.detail",
                            "Check the username, then the password or the secret variable it uses.",
                        )
                    ),
                ),
                AuthMethod::Key { .. } => failure(
                    code,
                    t(
                        "hostTest.failure.keyRefused.title",
                        "The server refused the key",
                    ),
                    tf(
                        "hostTest.failure.keyRefused.detail",
                        "Check that its public key is in {file} of {user} on the server, or pick another key.",
                        &[("file", "~/.ssh/authorized_keys"), ("user", &user)],
                    ),
                ),
                AuthMethod::Agent => failure(
                    code,
                    t(
                        "hostTest.failure.agentRefused.title",
                        "The SSH agent offered no accepted key",
                    ),
                    tf(
                        "hostTest.failure.agentRefused.detail",
                        "{detail}Check that the agent is running and holds a key authorized on the server.",
                        &[("detail", &detail)],
                    ),
                ),
            };
        }
        "invalid_passphrase" if is_key => {
            return failure(
                code,
                tf(
                    "hostTest.failure.wrongPassphrase.title",
                    "Wrong passphrase for {path}",
                    &path,
                ),
                format!(
                    "{}{}",
                    origin_text(false, from, auth),
                    t(
                        "hostTest.failure.wrongPassphrase.detail",
                        "Check the secret variable, or choose “Ask when connecting” and type it.",
                    )
                ),
            );
        }
        "host_key_rejected" => {
            return failure(
                code,
                t(
                    "hostTest.failure.hostKeyRejected.title",
                    "Host key not accepted",
                ),
                t(
                    "hostTest.failure.hostKeyRejected.detail",
                    "Test again and accept the key if the fingerprint matches the one from the server administrator.",
                ),
            );
        }
        "host_key_changed" => {
            return failure(
                code,
                t(
                    "hostTest.failure.hostKeyChanged.title",
                    "Host key has changed",
                ),
                tf(
                    "hostTest.failure.hostKeyChanged.detail",
                    "The server presents a different key than the one stored for {host}. Confirm it with the server administrator; to replace it, save the host and connect.",
                    &host,
                ),
            );
        }
        "host_key_revoked" => {
            return failure(
                code,
                t(
                    "hostTest.failure.hostKeyRevoked.title",
                    "Host key is revoked",
                ),
                tf(
                    "hostTest.failure.hostKeyRevoked.detail",
                    "The key presented by {host} is marked as revoked in known_hosts. Contact the server administrator.",
                    &host,
                ),
            );
        }
        "invalid_input" if is_key => {
            return failure(
                code,
                t("hostTest.failure.keyUnusable.title", "Key file not usable"),
                tf(
                    "hostTest.failure.keyUnusable.detail",
                    "{detail}Check the key path.",
                    &[("detail", &detail)],
                ),
            );
        }
        "io" | "not_found" => {
            if err.key == Some("errors.ssh.userKnownHostsUnreadable") {
                return failure(
                    code,
                    t(
                        "hostTest.failure.knownHostsUnreadable.title",
                        "Could not read known_hosts",
                    ),
                    detail.trim().to_owned(),
                );
            }
            if is_key {
                return failure(
                    code,
                    tf(
                        "hostTest.failure.keyUnreadable.title",
                        "Could not read {path}",
                        &path,
                    ),
                    tf(
                        "hostTest.failure.keyUnreadable.detail",
                        "{detail}Check the key path, or pick a registered key.",
                        &[("detail", &detail)],
                    ),
                );
            }
        }
        "keychain_unavailable" => {
            return failure(
                code,
                t(
                    "hostTest.failure.keychain.title",
                    "System keychain unavailable",
                ),
                t(
                    "hostTest.failure.keychain.detail",
                    "Unlock or enable it, or choose “Ask when connecting”.",
                ),
            );
        }
        "missing_variables" => {
            let title = t(
                "hostTest.failure.missingVariables.title",
                "Missing variables",
            );
            return match missing_names(err) {
                Some(names) => failure(
                    code,
                    title,
                    tf(
                        "common.error.missingVariables",
                        "{names}: {count, plural, one {define it} other {define them}} in the global or project variables.",
                        &[
                            ("names", &names.join(", ")),
                            ("count", &names.len().to_string()),
                        ],
                    ),
                ),
                None => failure(
                    code,
                    title,
                    tf(
                        "hostTest.failure.missingVariables.detail",
                        "{detail}Define them in the global or project variables.",
                        &[("detail", &detail)],
                    ),
                ),
            };
        }
        "busy" => {
            return failure(
                code,
                t("hostTest.failure.busy.title", "Too many tests are running"),
                t(
                    "hostTest.failure.busy.detail",
                    "Wait for one to finish, then test again.",
                ),
            );
        }
        _ => {}
    }
    failure(
        code,
        t("hostTest.failure.failed.title", "Test failed"),
        crate::connect::prompts::error_text(err),
    )
}

/// The prompt after a failure: a secret typed in the test prompt is asked again when refused;
/// a stored one is what is being tested.
pub fn prompt_after(auth: &AuthMethod, code: &str, typed: bool) -> Option<SecretPrompt> {
    let asked = code == "secret_required";
    match auth {
        AuthMethod::Password { .. } if asked || (typed && code == "auth_failed") => {
            Some(SecretPrompt {
                kind: SecretKind::Password,
                refused: !asked,
            })
        }
        AuthMethod::Key { .. } if asked || (typed && code == "invalid_passphrase") => {
            Some(SecretPrompt {
                kind: SecretKind::Passphrase,
                refused: !asked,
            })
        }
        _ => None,
    }
}

/// Mirrors the core's order: typed, else the secret variable, else the keychain.
pub fn origin(auth: &AuthMethod, typed: bool) -> Origin {
    if typed {
        Origin::Typed
    } else if reference(auth).is_empty() {
        Origin::Stored
    } else {
        Origin::Variable
    }
}

fn cancelled() -> CommandError {
    CommandError::from(carapace_core::ssh::SshError::Cancelled)
}

/// A route that does not resolve; nothing was connected.
fn unresolved_view(e: RouteFailure, auth: &AuthMethod) -> TestView {
    let RouteFailure { hop, error } = e;
    match hop {
        Some(place) => failure(
            error.code,
            if error.code == "missing_variables" {
                t(
                    "hostTest.failure.missingVariables.title",
                    "Missing variables",
                )
            } else {
                t("hostTest.failure.failed.title", "Test failed")
            },
            unresolved(&place, &error),
        ),
        None => {
            let planned = Planned {
                address: String::new(),
                key_path: String::new(),
                auth: auth.clone(),
            };
            failure_view(&error, origin(auth, false), auth, &planned)
        }
    }
}

fn planned(leg: &Leg, auth: AuthMethod) -> Planned {
    let target = &leg.target;
    Planned {
        address: format!("{}@{}:{}", target.username, target.hostname, target.port),
        key_path: match &target.auth {
            TargetAuth::Key { key_path, .. } => key_path.clone(),
            _ => String::new(),
        },
        auth,
    }
}

/// Runs `work` on the core with the test, which comes back with the result. Dropping the future
/// drops the test on the core side, closing what it opened.
async fn step(
    mut test: Test,
    credential: Option<Credential>,
    hop: Option<&HopContext>,
    cx: &mut AsyncWindowContext,
) -> Option<(Test, Result<Option<HostTestResult>, CommandError>)> {
    let (tx, mut events) = mpsc::unbounded::<ConnectEvent>();
    let emit: Emit = Arc::new(move |event| {
        let _ = tx.unbounded_send(event);
    });
    // Dropping this sender (the editor closed or the test was cancelled) stops the core test.
    let (_stop, stopped) = oneshot::channel::<()>();
    let (run, ssh) = cx
        .update(|_, cx| {
            let b = cx.backend();
            let ssh = b.ssh.clone();
            let core = ssh.clone();
            let run = b.spawn(async move {
                let result = {
                    let step = pin!(test.step(&core, credential, emit));
                    match futures::future::select(step, stopped).await {
                        Either::Left((result, _)) => result,
                        Either::Right(_) => Err(cancelled()),
                    }
                };
                (test, result)
            });
            (cx.spawn(async move |_| run.await), ssh)
        })
        .ok()?;
    let mut run = pin!(run.fuse());
    let mut answers: FuturesUnordered<LocalBoxFuture<'static, (String, bool)>> =
        FuturesUnordered::new();
    // Closed with the step: a prompt the core stopped waiting for has nothing to answer.
    let mut open = Vec::new();
    loop {
        futures::select_biased! {
            (request_id, accept) = answers.select_next_some() => {
                let _ = ssh.answer_host_key(&request_id, accept);
            }
            event = events.select_next_some() => {
                if let ConnectEvent::HostKeyPrompt { request_id, hostname, port, algorithm, fingerprint, .. } = event {
                    let question = HostKeyQuestion { hostname, port, algorithm, fingerprint };
                    match cx.update(|window, cx| ask_test_host_key(question, hop, window, cx)) {
                        Ok(pending) => {
                            open.push(pending.close);
                            answers.push(
                                async move { (request_id, pending.answer.await == Ok(true)) }
                                    .boxed_local(),
                            );
                        }
                        Err(_) => {
                            let _ = ssh.answer_host_key(&request_id, false);
                        }
                    }
                }
            },
            result = run => return result,
        }
    }
}

fn next_test_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("host-editor-test-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Runs the test to its end, one hop at a time, and returns the view to show. `progress` gets
/// the lines shown meanwhile.
pub async fn run(
    draft: Draft,
    environment: Option<String>,
    progress: impl Fn(TestView, &mut AsyncWindowContext),
    cx: &mut AsyncWindowContext,
) -> TestView {
    let auth = draft.host.auth.clone();
    let started = cx.update(|_, cx| {
        let b = cx.backend();
        let (store, ssh, draft) = (b.store.clone(), b.ssh.clone(), draft.clone());
        let start = b.blocking(move || Test::start(&store, &ssh, &draft, &next_test_id()));
        cx.spawn(async move |_| start.await)
    });
    let started = match started {
        Ok(started) => started.await,
        Err(_) => None,
    };
    let mut test = match started {
        Some(Ok(test)) => test,
        Some(Err(e)) => return unresolved_view(e, &auth),
        None => return cancelled_view(),
    };
    let names: Vec<String> = test.names();
    loop {
        let place = test.place();
        let last = place.n == place.total;
        let hop_auth = if last {
            auth.clone()
        } else {
            let id = test.leg().target.host_id.clone();
            let known = cx.update(|_, cx| {
                let model = AppModel::global(cx);
                model.read(cx).host(&id).map(|h| h.auth.clone())
            });
            match known {
                Ok(Some(auth)) => auth,
                _ => return cancelled_view(),
            }
        };
        let planned = planned(test.leg(), hop_auth);
        let hop = (place.total > 1).then(|| HopContext {
            place: place.clone(),
            target: names[names.len() - 1].clone(),
            previous: place.n.checked_sub(2).map(|i| names[i].clone()),
        });
        progress(
            if hop.is_some() {
                hop_view(&place)
            } else {
                testing_view(&planned.address)
            },
            cx,
        );
        let mut credential: Option<Credential> = None;
        loop {
            let typed = credential.is_some();
            let Some((back, result)) = step(test, credential.take(), hop.as_ref(), cx).await else {
                return cancelled_view();
            };
            test = back;
            let err = match result {
                Ok(Some(result)) => {
                    return success_view(&result, &auth, environment.as_deref(), &names);
                }
                Ok(None) => break,
                Err(err) => err,
            };
            if err.code == "cancelled" {
                return cancelled_view();
            }
            let auth = &planned.auth;
            let Some(prompt) = prompt_after(auth, err.code, typed) else {
                let view = failure_view(&err, origin(auth, typed), auth, &planned);
                return failed_at(view, &place, &test.reached());
            };
            let subject = match prompt.kind {
                SecretKind::Password => planned.address.clone(),
                SecretKind::Passphrase => planned.key_path.clone(),
            };
            let Ok(pending) =
                cx.update(|window, cx| ask_test_secret(prompt, subject, hop.as_ref(), window, cx))
            else {
                return cancelled_view();
            };
            match pending.answer.await {
                Ok(Some(c)) => credential = Some(c),
                _ => return cancelled_view(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(code: &'static str, message: &str) -> CommandError {
        CommandError::new(code, message.to_owned())
    }

    fn planned() -> Planned {
        Planned {
            address: "admin@db:22".into(),
            key_path: "/k/id".into(),
            auth: AuthMethod::Agent,
        }
    }

    #[test]
    fn durations_switch_to_seconds_at_one_second() {
        assert_eq!(duration(840), "840 ms");
        assert_eq!(duration(1260), "1.3 s");
    }

    #[test]
    fn only_typed_secrets_are_asked_again() {
        let pw = AuthMethod::Password { password: None };
        assert_eq!(
            prompt_after(&pw, "secret_required", false).map(|p| p.refused),
            Some(false)
        );
        assert!(prompt_after(&pw, "auth_failed", false).is_none());
        assert_eq!(
            prompt_after(&pw, "auth_failed", true).map(|p| p.refused),
            Some(true)
        );
        let key = AuthMethod::Key {
            key_path: "/k".into(),
            passphrase: Some("${pp}".into()),
        };
        assert!(prompt_after(&key, "invalid_passphrase", false).is_none());
        assert!(prompt_after(&key, "invalid_passphrase", true).is_some());
        assert!(prompt_after(&AuthMethod::Agent, "secret_required", false).is_none());
        assert_eq!(origin(&key, false), Origin::Variable);
        assert_eq!(origin(&pw, false), Origin::Stored);
        assert_eq!(origin(&pw, true), Origin::Typed);
    }

    #[test]
    fn failures_name_the_cause_and_the_next_step() {
        let pw = AuthMethod::Password {
            password: Some("${db_pw}".into()),
        };
        let v = failure_view(
            &err("network", "connection refused"),
            Origin::Typed,
            &pw,
            &planned(),
        );
        assert_eq!(v.title, "Could not reach db:22");
        assert_eq!(
            v.detail,
            "Connection refused. Check the hostname, the port and your network."
        );
        let v = failure_view(&err("auth_failed", "x"), Origin::Variable, &pw, &planned());
        assert_eq!(v.title, "The server rejected the password");
        assert!(v.detail.starts_with("The password came from ${db_pw}. "));
        let key = AuthMethod::Key {
            key_path: "/k/id".into(),
            passphrase: None,
        };
        let v = failure_view(&err("auth_failed", "x"), Origin::Stored, &key, &planned());
        assert!(v.detail.contains("~/.ssh/authorized_keys of admin"));
        let v = failure_view(
            &err("invalid_passphrase", "x"),
            Origin::Stored,
            &key,
            &planned(),
        );
        assert_eq!(v.title, "Wrong passphrase for /k/id");
        let v = failure_view(&err("weird", "boom"), Origin::Typed, &key, &planned());
        assert_eq!((v.title.as_ref(), v.code), ("Test failed", Some("weird")));
    }

    #[test]
    fn success_names_how_it_authenticated() {
        let result = HostTestResult {
            address: "admin@db:22".into(),
            auth_kind: AuthKind::Password,
            secret_source: Some(SecretSource::Variable),
            duration_ms: 120,
        };
        let pw = AuthMethod::Password {
            password: Some("${db_pw}".into()),
        };
        let v = success_view(&result, &pw, Some("Staging"), &["db".to_owned()]);
        assert_eq!(v.title, "Connected as admin@db:22");
        assert_eq!(v.detail, "Password from ${db_pw} · 120 ms · Staging");
    }

    #[test]
    fn a_route_is_named_in_the_lines_of_a_test() {
        let place = Place {
            name: "app-gw".into(),
            n: 2,
            total: 3,
        };
        assert_eq!(hop_view(&place).title, "Testing app-gw (2 of 3)…");
        let pw = AuthMethod::Password { password: None };
        let v = failure_view(&err("network", "x"), Origin::Typed, &pw, &planned());
        let v = failed_at(v, &place, &["bastion".to_owned()]);
        assert_eq!(v.title, "Stopped at app-gw (2 of 3): Could not reach db:22");
        assert!(v.detail.ends_with("Reached: bastion"));
        let result = HostTestResult {
            address: "admin@db:22".into(),
            auth_kind: AuthKind::Agent,
            secret_source: None,
            duration_ms: 120,
        };
        let names = ["bastion", "app-gw", "db"].map(str::to_owned);
        let v = success_view(&result, &AuthMethod::Agent, None, &names);
        assert_eq!(v.title, "Connected as admin@db:22 through bastion → app-gw");
    }
}
