//! "Test connection" of a host form as typed, not the saved host: handshake, host key check,
//! authentication, then disconnect. Its jump hosts are reached the same way first. Nothing is
//! saved; a typed credential is never stored.

use crate::config::{ConfigStore, HostInput};
use crate::error::CommandError;
use crate::keychain::check_secret;
use crate::resolve::{self, required};
use crate::resolve::{Leg, Place, RouteFailure};
use crate::ssh::{Credential, Emit, HostTestResult, SshManager, TestTicket};

type Res<T> = Result<T, CommandError>;

const MAX_TEST_ID_CHARS: usize = 128;

fn check_test_id(test_id: &str) -> Res<()> {
    required("testId", test_id)?;
    if test_id.chars().count() > MAX_TEST_ID_CHARS {
        return Err(CommandError::new(
            "invalid_input",
            crate::text!(
                "errors.ssh.testIdTooLong",
                "testId is longer than {max} characters",
                max = MAX_TEST_ID_CHARS
            ),
        ));
    }
    Ok(())
}

fn optional<'a>(name: &str, value: &'a Option<String>) -> Res<Option<&'a str>> {
    match value.as_deref() {
        Some(v) => required(name, v).map(|()| Some(v)),
        None => Ok(None),
    }
}

/// The host form a test runs on and where it is resolved: in the scope `project_id` (None:
/// Home), under `environment_id` of that project or none. `host_id` (the host being edited)
/// makes its saved connection secret for that environment a candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub host: HostInput,
    pub project_id: Option<String>,
    pub host_id: Option<String>,
    pub environment_id: Option<String>,
}

/// The draft resolved with the variables of its scope: what the test will connect to, its jump
/// hosts first.
pub fn route(store: &ConfigStore, draft: &Draft) -> Result<Vec<Leg>, RouteFailure> {
    let project_id = optional("projectId", &draft.project_id)?;
    let host_id = optional("hostId", &draft.host_id)?;
    let environment_id = optional("environmentId", &draft.environment_id)?;
    resolve::draft_route(store, &draft.host, project_id, host_id, environment_id)
}

/// A test under way, one hop at a time, so a secret is asked for the hop that needs it and is
/// given to no other. Dropping it closes what it opened.
pub struct Test {
    ticket: TestTicket,
    legs: Vec<Leg>,
    reached: usize,
}

impl Test {
    pub fn start(
        store: &ConfigStore,
        ssh: &SshManager,
        draft: &Draft,
        test_id: &str,
    ) -> Result<Self, RouteFailure> {
        check_test_id(test_id)?;
        // Registered first, so a cancel sent while the draft is resolved is not lost.
        let ticket = ssh.start_test(test_id).map_err(CommandError::from)?;
        Ok(Self {
            ticket,
            legs: route(store, draft)?,
            reached: 0,
        })
    }

    /// The hop the next step connects to; the last one is the host itself.
    pub fn leg(&self) -> &Leg {
        &self.legs[self.reached.min(self.legs.len() - 1)]
    }

    /// The names of the whole route, the host last.
    pub fn names(&self) -> Vec<String> {
        self.legs.iter().map(|l| l.name.clone()).collect()
    }

    pub fn place(&self) -> Place {
        Place {
            name: self.leg().name.clone(),
            n: self.reached.min(self.legs.len() - 1) + 1,
            total: self.legs.len(),
        }
    }

    /// The names of the jump hosts reached so far.
    pub fn reached(&self) -> Vec<String> {
        let reached = self.reached.min(self.legs.len() - 1);
        self.legs[..reached]
            .iter()
            .map(|l| l.name.clone())
            .collect()
    }

    /// Connects to the next hop with `credential`, meant for that hop only. `None`: a jump host
    /// was reached, the test goes on. After an error the same hop can be tried again with
    /// another credential. Dropping the future cancels the step: its connection closes and a
    /// pending host key prompt resolves as rejected.
    pub async fn step(
        &mut self,
        ssh: &SshManager,
        credential: Option<Credential>,
        emit: Emit,
    ) -> Res<Option<HostTestResult>> {
        if let Some(c) = &credential {
            check_secret(&c.secret)?;
        }
        let target = self.leg().target.clone();
        if self.reached + 1 < self.legs.len() {
            ssh.probe_jump(&mut self.ticket, &target, credential, emit)
                .await?;
            self.reached += 1;
            return Ok(None);
        }
        let result = ssh
            .probe(&mut self.ticket, &target, credential, emit)
            .await?;
        Ok(Some(result))
    }
}

/// A whole test, with `credential` for the host itself.
#[cfg(test)]
async fn run(
    store: &ConfigStore,
    ssh: &SshManager,
    draft: &Draft,
    test_id: &str,
    emit: Emit,
    mut credential: Option<Credential>,
) -> Res<HostTestResult> {
    let mut test = Test::start(store, ssh, draft, test_id)?;
    loop {
        let place = test.place();
        let secret = if place.n == place.total {
            credential.take()
        } else {
            None
        };
        if let Some(result) = test.step(ssh, secret, emit.clone()).await? {
            return Ok(result);
        }
    }
}

pub fn cancel(ssh: &SshManager, test_id: &str) -> Res<()> {
    check_test_id(test_id)?;
    Ok(ssh.cancel_test(test_id)?)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod e2e_tests;
