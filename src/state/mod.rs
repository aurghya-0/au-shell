//! Shell variable state, environment construction, and background jobs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use crate::sys::process::Pid;

/// One shell variable, which may be set, unset-but-exported, or unexported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Variable {
    pub(crate) value: Option<Vec<u8>>,
    pub(crate) exported: bool,
}

/// One background child job. Background inputs are wrapped in a single child,
/// so the job's status is that child's exit status.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BackgroundJob {
    pub(crate) pid: Pid,
}

/// Persistent shell state shared by evaluation and builtins.
pub(crate) struct ShellState {
    variables: BTreeMap<Vec<u8>, Variable>,
    shell_name: Vec<u8>,
    positional: Vec<Vec<u8>>,
    pub(crate) last_status: u8,
    pub(crate) interactive: bool,
    pub(crate) background: Vec<BackgroundJob>,
    pub(crate) last_bg_pid: Option<Pid>,
}

impl ShellState {
    pub(crate) fn new(interactive: bool, shell_name: Vec<u8>, positional: Vec<Vec<u8>>) -> Self {
        let mut variables = BTreeMap::new();
        for (key, value) in std::env::vars_os() {
            variables.insert(
                key.as_bytes().to_vec(),
                Variable {
                    value: Some(value.as_bytes().to_vec()),
                    exported: true,
                },
            );
        }

        let pwd = std::env::current_dir()
            .ok()
            .map(|path| path.into_os_string().into_vec())
            .unwrap_or_else(|| b"/".to_vec());
        variables.insert(
            b"PWD".to_vec(),
            Variable {
                value: Some(pwd),
                exported: true,
            },
        );

        Self {
            variables,
            shell_name,
            positional,
            last_status: 0,
            interactive,
            background: Vec::new(),
            last_bg_pid: None,
        }
    }

    pub(crate) fn shell_name(&self) -> &[u8] {
        &self.shell_name
    }

    pub(crate) fn positional(&self) -> &[Vec<u8>] {
        &self.positional
    }

    pub(crate) fn get(&self, name: &[u8]) -> Option<&[u8]> {
        self.variables
            .get(name)
            .and_then(|variable| variable.value.as_deref())
    }

    pub(crate) fn get_path(&self) -> Option<OsString> {
        self.get(b"PATH")
            .map(|bytes| OsString::from_vec(bytes.to_vec()))
    }

    pub(crate) fn snapshot(&self, name: &[u8]) -> Option<Variable> {
        self.variables.get(name).cloned()
    }

    pub(crate) fn restore(&mut self, name: Vec<u8>, value: Option<Variable>) {
        match value {
            Some(variable) => {
                self.variables.insert(name, variable);
            }
            None => {
                self.variables.remove(&name);
            }
        }
    }

    /// Assigns a value, preserving the variable's existing export flag.
    pub(crate) fn assign(&mut self, name: &[u8], value: Vec<u8>) {
        self.variables
            .entry(name.to_vec())
            .and_modify(|variable| variable.value = Some(value.clone()))
            .or_insert_with(|| Variable {
                value: Some(value),
                exported: false,
            });
    }

    /// Assigns a value and exports it.
    pub(crate) fn assign_exported(&mut self, name: &[u8], value: Vec<u8>) {
        self.variables.insert(
            name.to_vec(),
            Variable {
                value: Some(value),
                exported: true,
            },
        );
    }

    /// Marks an existing or not-yet-set variable for export.
    pub(crate) fn export(&mut self, name: &[u8]) {
        self.variables
            .entry(name.to_vec())
            .and_modify(|variable| variable.exported = true)
            .or_insert(Variable {
                value: None,
                exported: true,
            });
    }

    pub(crate) fn unset(&mut self, name: &[u8]) {
        self.variables.remove(name);
    }

    /// Builds the exported environment in deterministic name order.
    pub(crate) fn environment(&self) -> Vec<OsString> {
        self.environment_with_overrides(&[])
    }

    /// Builds the environment with temporary prefix assignments layered on.
    pub(crate) fn environment_with_overrides(
        &self,
        overrides: &[(Vec<u8>, Vec<u8>)],
    ) -> Vec<OsString> {
        let mut environment = Vec::with_capacity(self.variables.len() + overrides.len());
        for (name, variable) in &self.variables {
            if let Some((_, override_value)) = overrides.iter().rev().find(|(key, _)| key == name) {
                environment.push(join_env(name, override_value));
                continue;
            }
            if !variable.exported {
                continue;
            }
            let Some(value) = &variable.value else {
                continue;
            };
            environment.push(join_env(name, value));
        }
        for (index, (name, value)) in overrides.iter().enumerate() {
            if self.variables.contains_key(name) {
                continue;
            }
            let is_last = !overrides[index + 1..]
                .iter()
                .any(|(later_name, _)| later_name == name);
            if is_last {
                environment.push(join_env(name, value));
            }
        }
        environment
    }

    pub(crate) fn pwd_bytes(&self) -> Vec<u8> {
        self.get(b"PWD")
            .map(<[u8]>::to_vec)
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|path| path.into_os_string().into_vec())
            })
            .unwrap_or_else(|| b"/".to_vec())
    }

    pub(crate) fn add_background(&mut self, pid: Pid) {
        self.background.push(BackgroundJob { pid });
        self.last_bg_pid = Some(pid);
    }

    /// Lists exported variables in name order for `export -p`.
    pub(crate) fn exported_variables(&self) -> Vec<(&[u8], Option<&[u8]>)> {
        self.variables
            .iter()
            .filter(|(_, variable)| variable.exported)
            .map(|(name, variable)| (name.as_slice(), variable.value.as_deref()))
            .collect()
    }
}

fn join_env(name: &[u8], value: &[u8]) -> OsString {
    let mut bytes = Vec::with_capacity(name.len() + 1 + value.len());
    bytes.extend_from_slice(name);
    bytes.push(b'=');
    bytes.extend_from_slice(value);
    OsString::from_vec(bytes)
}
