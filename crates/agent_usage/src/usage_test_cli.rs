//! Made-up programs for the readers that run another tool: which are
//! installed, what they print and what they were asked.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use zeroize::Zeroizing;

use crate::{
    usage_cli::{Call, NotRun, Programs, Ran},
    usage_keyring::{Answer, Item, Keyring, Lookup, Unreadable},
};

type Respond = dyn Fn(&Call) -> Result<Ran, NotRun> + Send + Sync;

pub(crate) struct FakePrograms {
    installed: Vec<(&'static str, PathBuf)>,
    respond: Box<Respond>,
    calls: Mutex<Vec<Call>>,
    looked_for: Mutex<Vec<String>>,
}

impl Default for FakePrograms {
    /// Nothing is installed.
    fn default() -> Self {
        Self::new(Vec::new(), |_| Err(NotRun::Failed))
    }
}

impl FakePrograms {
    pub(crate) fn new(
        installed: Vec<(&'static str, PathBuf)>,
        respond: impl Fn(&Call) -> Result<Ran, NotRun> + Send + Sync + 'static,
    ) -> Self {
        Self {
            installed,
            respond: Box::new(respond),
            calls: Mutex::default(),
            looked_for: Mutex::default(),
        }
    }

    pub(crate) fn find(&self, name: &str) -> Option<PathBuf> {
        self.looked_for.lock().unwrap().push(name.to_string());
        self.installed
            .iter()
            .find(|(installed, _)| *installed == name)
            .map(|(_, path)| path.clone())
    }

    pub(crate) fn run(&self, call: Call) -> Result<Ran, NotRun> {
        let answer = (self.respond)(&call);
        self.calls.lock().unwrap().push(call);
        answer
    }

    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// The arguments of each run, joined.
    pub(crate) fn runs(&self) -> Vec<String> {
        self.calls()
            .iter()
            .map(|call| call.args.join(" "))
            .collect()
    }

    pub(crate) fn looked_for(&self) -> Vec<String> {
        self.looked_for.lock().unwrap().clone()
    }

    pub(crate) fn programs(self: &Arc<Self>) -> Programs {
        Programs {
            stand_in: Some(self.clone()),
        }
    }
}

pub(crate) fn exited(code: i32, stdout: &str, stderr: &str) -> Result<Ran, NotRun> {
    Ok(Ran {
        code: Some(code),
        stdout: Zeroizing::new(stdout.as_bytes().to_vec()),
        stderr: stderr.as_bytes().to_vec(),
    })
}

pub(crate) fn printed(stdout: &str) -> Result<Ran, NotRun> {
    exited(0, stdout, "")
}

/// A made-up keyring, and the entries it was asked for.
#[derive(Default)]
pub(crate) struct FakeKeyring {
    /// By service: the secret, or `None` for an entry that cannot be read.
    pub(crate) entries: Vec<(&'static str, Option<String>)>,
    /// Whether it behaves as macOS does with another program's entry.
    pub(crate) macos: bool,
    asked: Mutex<Vec<&'static str>>,
}

impl FakeKeyring {
    pub(crate) fn holding(entries: &[(&'static str, &str)]) -> Self {
        Self {
            entries: entries
                .iter()
                .map(|(service, secret)| (*service, Some(secret.to_string())))
                .collect(),
            ..Self::default()
        }
    }

    pub(crate) fn locked(service: &'static str) -> Self {
        Self {
            entries: vec![(service, None)],
            ..Self::default()
        }
    }

    pub(crate) fn asked(&self) -> Vec<&'static str> {
        self.asked.lock().unwrap().clone()
    }

    pub(crate) fn read(&self, item: Item) -> Answer {
        self.asked.lock().unwrap().push(item.service);
        match self
            .entries
            .iter()
            .find(|(service, _)| *service == item.service)
        {
            Some((_, Some(secret))) => Ok(Lookup::Found(Zeroizing::new(secret.clone()))),
            Some((_, None)) => Err(Unreadable),
            None => Ok(Lookup::Missing),
        }
    }

    pub(crate) fn holds(&self, item: Item) -> Result<bool, Unreadable> {
        Ok(matches!(self.read(item)?, Lookup::Found(_)))
    }

    pub(crate) fn keyring(self: &Arc<Self>) -> Keyring {
        Keyring {
            stand_in: Some(self.clone()),
        }
    }
}
