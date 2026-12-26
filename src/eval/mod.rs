//! Evaluation and execution for the Phase 2 shell runtime.

use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use crate::builtins::{self, BuiltinOutcome};
use crate::cli::{InputSource, Invocation};
use crate::diag::Source;
use crate::exit;
use crate::state::{ShellState, Variable};
use crate::syntax::{
    self, AndOr, AndOrOp, Assignment, Command, CommandKind, List, ListItem, Pipeline, Program,
    Redirection, RedirectionKind, SimpleCommand, Word,
};
use crate::sys::fd::{self, CLOSE_FD, FdAction};
use crate::sys::process::{
    self, CommandError, ForkOutcome, Pid, ProcessGroup, status_to_exit_code, wait_for_pid,
};
use crate::sys::{create_pipe, io_error_message, temp};

/// Result of evaluating a parsed program or command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProgramOutcome {
    Status(u8),
    Exit(u8),
}

impl ProgramOutcome {
    fn status(self) -> u8 {
        match self {
            Self::Status(status) | Self::Exit(status) => status,
        }
    }
}

/// Shell runtime with persistent state.
pub(crate) struct Shell {
    pub(crate) state: ShellState,
    job_child: bool,
}

impl Shell {
    pub(crate) fn new(interactive: bool) -> Self {
        Self {
            state: ShellState::new(interactive),
            job_child: false,
        }
    }

    pub(crate) fn execute_program(
        &mut self,
        program: &Program,
        initial_status: u8,
    ) -> ProgramOutcome {
        self.state.last_status = initial_status;
        let outcome = if program.list.items.is_empty() {
            ProgramOutcome::Status(initial_status)
        } else {
            self.execute_list(&program.list, program)
        };
        self.state.last_status = outcome.status();
        outcome
    }

    pub(crate) fn current_status(&self) -> u8 {
        self.state.last_status
    }

    fn execute_list(&mut self, list: &List, program: &Program) -> ProgramOutcome {
        let mut last = ProgramOutcome::Status(self.state.last_status);
        for item in &list.items {
            last = if item.background {
                self.execute_background(item, program)
            } else {
                self.execute_and_or(&item.and_or, program)
            };
            if let ProgramOutcome::Status(status) = last {
                self.state.last_status = status;
            }
            if matches!(last, ProgramOutcome::Exit(_)) {
                return last;
            }
        }
        last
    }

    fn execute_background(&mut self, item: &ListItem, program: &Program) -> ProgramOutcome {
        match process::fork_process() {
            Ok(ForkOutcome::Child) => {
                self.job_child = true;
                self.state.background.clear();
                if let Err(error) = process::child_set_process_group(ProcessGroup::New) {
                    eprintln!("aush: set process group: {}", io_error_message(&error));
                    process::exit_process(exit::GENERAL);
                }
                let outcome = self.execute_and_or(&item.and_or, program);
                process::exit_process(outcome.status());
            }
            Ok(ForkOutcome::Parent(pid)) => {
                let _ = process::parent_set_process_group(pid, ProcessGroup::New);
                self.state.add_background(pid);
                ProgramOutcome::Status(exit::SUCCESS)
            }
            Err(error) => {
                eprintln!("aush: fork: {}", io_error_message(&error));
                ProgramOutcome::Status(exit::GENERAL)
            }
        }
    }

    fn execute_and_or(&mut self, and_or: &AndOr, program: &Program) -> ProgramOutcome {
        let mut outcome = self.execute_pipeline(&and_or.first, program);
        if let ProgramOutcome::Status(status) = outcome {
            self.state.last_status = status;
        }
        if matches!(outcome, ProgramOutcome::Exit(_)) {
            return outcome;
        }

        for (op, pipeline) in &and_or.rest {
            let status = outcome.status();
            let should_run = match op {
                AndOrOp::And => status == exit::SUCCESS,
                AndOrOp::Or => status != exit::SUCCESS,
            };
            if should_run {
                outcome = self.execute_pipeline(pipeline, program);
                if let ProgramOutcome::Status(status) = outcome {
                    self.state.last_status = status;
                }
                if matches!(outcome, ProgramOutcome::Exit(_)) {
                    return outcome;
                }
            }
        }
        outcome
    }

    fn execute_pipeline(&mut self, pipeline: &Pipeline, program: &Program) -> ProgramOutcome {
        let outcome = if pipeline.commands.len() == 1 {
            self.execute_command(&pipeline.commands[0], program)
        } else {
            self.execute_multi_pipeline(pipeline, program)
        };
        match outcome {
            ProgramOutcome::Status(status) if pipeline.negated => {
                ProgramOutcome::Status(if status == exit::SUCCESS {
                    exit::GENERAL
                } else {
                    exit::SUCCESS
                })
            }
            other => other,
        }
    }

    fn execute_command(&mut self, command: &Command, program: &Program) -> ProgramOutcome {
        match &command.kind {
            CommandKind::Simple(simple) => {
                self.execute_simple(simple, &command.redirections, program)
            }
            CommandKind::Group(list) => {
                let result = apply_redirections_temporary(&command.redirections, program);
                let _applied = match result {
                    Ok(applied) => applied,
                    Err(message) => {
                        eprintln!("aush: {message}");
                        return ProgramOutcome::Status(exit::GENERAL);
                    }
                };
                self.execute_list(list, program)
            }
            CommandKind::Subshell(list) => {
                self.execute_subshell(list, &command.redirections, program)
            }
        }
    }

    fn execute_subshell(
        &mut self,
        list: &List,
        redirections: &[Redirection],
        program: &Program,
    ) -> ProgramOutcome {
        let targets = match redirection_target_fds(redirections) {
            Ok(targets) => targets,
            Err(message) => {
                eprintln!("aush: {message}");
                return ProgramOutcome::Status(exit::GENERAL);
            }
        };
        let prepared = match prepare_redirections(redirections, program, &targets) {
            Ok(prepared) => prepared,
            Err(message) => {
                eprintln!("aush: {message}");
                return ProgramOutcome::Status(exit::GENERAL);
            }
        };
        let temporary = prepared.source_fds();

        match process::fork_process() {
            Ok(ForkOutcome::Child) => {
                self.state.background.clear();
                if let Err(message) = apply_actions_in_child(&prepared.actions) {
                    eprintln!("aush: {message}");
                    process::exit_process(exit::GENERAL);
                }
                close_temporary_fds(&temporary, &prepared.actions);
                let outcome = self.execute_list(list, program);
                process::exit_process(outcome.status());
            }
            Ok(ForkOutcome::Parent(pid)) => {
                drop(prepared);
                match wait_for_pid(pid) {
                    Ok(status) => ProgramOutcome::Status(status_to_exit_code(status)),
                    Err(error) => {
                        eprintln!("aush: wait: {}", io_error_message(&error));
                        ProgramOutcome::Status(exit::GENERAL)
                    }
                }
            }
            Err(error) => {
                eprintln!("aush: fork: {}", io_error_message(&error));
                ProgramOutcome::Status(exit::GENERAL)
            }
        }
    }

    fn execute_simple(
        &mut self,
        simple: &SimpleCommand,
        redirections: &[Redirection],
        program: &Program,
    ) -> ProgramOutcome {
        let name_and_args = simple_name_and_args(simple);
        let external = match &name_and_args {
            Some((name, args)) if !builtins::is_builtin(name) => Some((name.clone(), args.clone())),
            _ => None,
        };

        if let Some((name, args)) = external {
            let targets = match redirection_target_fds(redirections) {
                Ok(targets) => targets,
                Err(message) => {
                    eprintln!("aush: {message}");
                    return ProgramOutcome::Status(exit::GENERAL);
                }
            };
            let prepared = match prepare_redirections(redirections, program, &targets) {
                Ok(prepared) => prepared,
                Err(message) => {
                    eprintln!("aush: {message}");
                    return ProgramOutcome::Status(exit::GENERAL);
                }
            };
            let overrides = assignment_overrides(&simple.assignments);
            let plan = match self.plan_external(&name, &args, &overrides) {
                Ok(plan) => plan,
                Err(error) => {
                    eprintln!("aush: {}", error.message());
                    drop(prepared);
                    return ProgramOutcome::Status(error.exit_code());
                }
            };
            let result = process::spawn_with_redirections(
                plan.program.as_os_str(),
                &plan.argv,
                Some(&plan.env),
                ProcessGroup::Inherit,
                &prepared.actions,
            );
            drop(prepared);
            return match result {
                Ok(child) => match child.wait() {
                    Ok(status) => ProgramOutcome::Status(status_to_exit_code(status)),
                    Err(error) => {
                        eprintln!("aush: wait: {}", io_error_message(&error));
                        ProgramOutcome::Status(exit::GENERAL)
                    }
                },
                Err(error) => {
                    eprintln!("aush: {}", error.message());
                    ProgramOutcome::Status(error.exit_code())
                }
            };
        }

        let is_exec = name_and_args
            .as_ref()
            .is_some_and(|(name, _)| name.as_slice() == b"exec");
        if is_exec {
            if let Err(message) = apply_redirections_permanently(redirections, program) {
                eprintln!("aush: {message}");
                return ProgramOutcome::Status(exit::GENERAL);
            }
            return self.execute_simple_body(simple, program);
        }

        let applied = match apply_redirections_temporary(redirections, program) {
            Ok(applied) => applied,
            Err(message) => {
                eprintln!("aush: {message}");
                return ProgramOutcome::Status(exit::GENERAL);
            }
        };
        let outcome = self.execute_simple_body(simple, program);
        drop(applied);
        outcome
    }

    fn execute_simple_body(&mut self, simple: &SimpleCommand, program: &Program) -> ProgramOutcome {
        let Some((name, args)) = simple_name_and_args(simple) else {
            for assignment in &simple.assignments {
                self.state
                    .assign(&assignment.name, assignment.value.literal_bytes());
            }
            return ProgramOutcome::Status(exit::SUCCESS);
        };

        let overrides = assignment_overrides(&simple.assignments);
        if !builtins::is_builtin(&name) {
            let plan = match self.plan_external(&name, &args, &overrides) {
                Ok(plan) => plan,
                Err(error) => {
                    eprintln!("aush: {}", error.message());
                    return ProgramOutcome::Status(error.exit_code());
                }
            };
            return match process::spawn_with_redirections(
                plan.program.as_os_str(),
                &plan.argv,
                Some(&plan.env),
                ProcessGroup::Inherit,
                &[],
            ) {
                Ok(child) => match child.wait() {
                    Ok(status) => ProgramOutcome::Status(status_to_exit_code(status)),
                    Err(error) => {
                        eprintln!("aush: wait: {}", io_error_message(&error));
                        ProgramOutcome::Status(exit::GENERAL)
                    }
                },
                Err(error) => {
                    eprintln!("aush: {}", error.message());
                    ProgramOutcome::Status(error.exit_code())
                }
            };
        }

        let saved = self.apply_temporary_state(&overrides);
        let outcome = self.dispatch_builtin(&name, &args, program);
        self.restore_state(saved);
        outcome
    }

    fn apply_temporary_state(
        &mut self,
        overrides: &[(Vec<u8>, Vec<u8>)],
    ) -> Vec<(Vec<u8>, Option<Variable>)> {
        let mut saved = Vec::with_capacity(overrides.len());
        for (name, value) in overrides {
            saved.push((name.clone(), self.state.snapshot(name)));
            self.state.assign_exported(name, value.clone());
        }
        saved
    }

    fn restore_state(&mut self, saved: Vec<(Vec<u8>, Option<Variable>)>) {
        for (name, value) in saved.into_iter().rev() {
            self.state.restore(name, value);
        }
    }

    fn dispatch_builtin(
        &mut self,
        name: &[u8],
        args: &[Vec<u8>],
        program: &Program,
    ) -> ProgramOutcome {
        match name {
            b"exec" => self.run_exec_builtin(args),
            b"command" => self.run_command_builtin(args, program),
            b"type" => ProgramOutcome::Status(self.run_type_builtin(args)),
            _ => match builtins::run(&mut self.state, name, args) {
                BuiltinOutcome::Status(status) => ProgramOutcome::Status(status),
                BuiltinOutcome::Exit(status) => ProgramOutcome::Exit(status),
                BuiltinOutcome::NotBuiltin => {
                    eprintln!("aush: {}: command not found", String::from_utf8_lossy(name));
                    ProgramOutcome::Status(exit::NOT_FOUND)
                }
            },
        }
    }

    fn run_exec_builtin(&mut self, args: &[Vec<u8>]) -> ProgramOutcome {
        if args.is_empty() {
            return ProgramOutcome::Status(exit::SUCCESS);
        }
        let name = &args[0];
        let name_os = OsStr::from_bytes(name);
        let path = self.state.get_path();
        let program = match process::resolve_command(name_os, path.as_deref()) {
            Ok(program) => program,
            Err(error) => {
                eprintln!("aush: {}", error.message());
                let status = error.exit_code();
                return if self.state.interactive {
                    ProgramOutcome::Status(status)
                } else {
                    ProgramOutcome::Exit(status)
                };
            }
        };
        let mut argv = Vec::with_capacity(args.len());
        for arg in args {
            argv.push(OsString::from_vec(arg.clone()));
        }
        let env = self.state.environment();
        let error = process::exec_current(program.as_os_str(), &argv, &env);
        eprintln!("aush: {}", error.message());
        let status = error.exit_code();
        if self.state.interactive {
            ProgramOutcome::Status(status)
        } else {
            ProgramOutcome::Exit(status)
        }
    }

    fn run_command_builtin(&mut self, args: &[Vec<u8>], program: &Program) -> ProgramOutcome {
        let mut print_mode = None;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == b"--" {
                index += 1;
                break;
            }
            if arg.len() > 1 && arg[0] == b'-' {
                for &flag in &arg[1..] {
                    match flag {
                        b'v' => print_mode = Some(false),
                        b'V' => print_mode = Some(true),
                        other => {
                            eprintln!("aush: command: invalid option: -{}", other as char);
                            return ProgramOutcome::Status(exit::USAGE);
                        }
                    }
                }
                index += 1;
                continue;
            }
            break;
        }

        if let Some(verbose) = print_mode {
            if index >= args.len() {
                return ProgramOutcome::Status(exit::SUCCESS);
            }
            let mut status = exit::SUCCESS;
            let mut output = Vec::new();
            for name in &args[index..] {
                match self.lookup_name(name) {
                    Some(Lookup::Builtin) => {
                        if verbose {
                            output.extend_from_slice(name);
                            output.extend_from_slice(b" is a shell builtin\n");
                        } else {
                            output.extend_from_slice(name);
                            output.push(b'\n');
                        }
                    }
                    Some(Lookup::External(path)) => {
                        if verbose {
                            output.extend_from_slice(name);
                            output.extend_from_slice(b" is ");
                        }
                        output.extend_from_slice(path.as_os_str().as_bytes());
                        output.push(b'\n');
                    }
                    None => status = exit::GENERAL,
                }
            }
            if let Err(error) = fd::write_all(libc::STDOUT_FILENO, &output) {
                eprintln!("aush: command: {}", io_error_message(&error));
                return ProgramOutcome::Status(exit::GENERAL);
            }
            return ProgramOutcome::Status(status);
        }

        if index >= args.len() {
            return ProgramOutcome::Status(exit::SUCCESS);
        }
        let name = args[index].clone();
        let rest = &args[index + 1..];
        let mut words = Vec::with_capacity(rest.len() + 1);
        words.push(Word::from_literal(name));
        for arg in rest {
            words.push(Word::from_literal(arg.clone()));
        }
        let simple = SimpleCommand {
            assignments: Vec::new(),
            words,
        };
        self.execute_simple_body(&simple, program)
    }

    fn run_type_builtin(&mut self, args: &[Vec<u8>]) -> u8 {
        let mut start = 0;
        if args.first().map(Vec::as_slice) == Some(b"--") {
            start = 1;
        }
        if start == args.len() {
            return exit::SUCCESS;
        }
        let mut status = exit::SUCCESS;
        let mut output = Vec::new();
        for name in &args[start..] {
            match self.lookup_name(name) {
                Some(Lookup::Builtin) => {
                    output.extend_from_slice(name);
                    output.extend_from_slice(b" is a shell builtin\n");
                }
                Some(Lookup::External(path)) => {
                    output.extend_from_slice(name);
                    output.extend_from_slice(b" is ");
                    output.extend_from_slice(path.as_os_str().as_bytes());
                    output.push(b'\n');
                }
                None => {
                    eprintln!("aush: type: {}: not found", String::from_utf8_lossy(name));
                    status = exit::GENERAL;
                }
            }
        }
        if !output.is_empty()
            && let Err(error) = fd::write_all(libc::STDOUT_FILENO, &output)
        {
            eprintln!("aush: type: {}", io_error_message(&error));
            return exit::GENERAL;
        }
        status
    }

    fn lookup_name(&self, name: &[u8]) -> Option<Lookup> {
        if builtins::is_builtin(name) {
            return Some(Lookup::Builtin);
        }
        if name.contains(&0) {
            return None;
        }
        let name_os = OsStr::from_bytes(name);
        if name_os.as_bytes().contains(&b'/') {
            let path = PathBuf::from(name_os);
            if process::is_executable_file(&path) {
                return Some(Lookup::External(path));
            }
            return None;
        }
        let path = self.state.get_path();
        process::resolve_command(name_os, path.as_deref())
            .ok()
            .map(Lookup::External)
    }

    fn plan_external(
        &self,
        name: &[u8],
        args: &[Vec<u8>],
        overrides: &[(Vec<u8>, Vec<u8>)],
    ) -> Result<ExternalPlan, CommandError> {
        let path_override = overrides
            .iter()
            .rev()
            .find(|(key, _)| key == b"PATH")
            .map(|(_, value)| OsString::from_vec(value.clone()))
            .or_else(|| self.state.get_path());
        let program = process::resolve_command(OsStr::from_bytes(name), path_override.as_deref())?;
        let env = self.state.environment_with_overrides(overrides);
        let mut argv = Vec::with_capacity(args.len() + 1);
        argv.push(OsString::from_vec(name.to_vec()));
        for arg in args {
            argv.push(OsString::from_vec(arg.clone()));
        }
        Ok(ExternalPlan { program, argv, env })
    }

    fn execute_multi_pipeline(&mut self, pipeline: &Pipeline, program: &Program) -> ProgramOutcome {
        let count = pipeline.commands.len();
        let mut prepared = Vec::with_capacity(count);
        for command in &pipeline.commands {
            let targets = match redirection_target_fds(&command.redirections) {
                Ok(targets) => targets,
                Err(message) => {
                    eprintln!("aush: {message}");
                    return ProgramOutcome::Status(exit::GENERAL);
                }
            };
            match prepare_redirections(&command.redirections, program, &targets) {
                Ok(redirections) => prepared.push(redirections),
                Err(message) => {
                    eprintln!("aush: {message}");
                    return ProgramOutcome::Status(exit::GENERAL);
                }
            }
        }

        let mut pipes = Vec::with_capacity(count - 1);
        for _ in 0..count - 1 {
            match create_pipe(true, false) {
                Ok(pipe) => pipes.push(pipe),
                Err(error) => {
                    eprintln!("aush: pipe: {}", io_error_message(&error));
                    return ProgramOutcome::Status(exit::GENERAL);
                }
            }
        }

        let mut all_temporary = Vec::new();
        for (read_end, write_end) in &pipes {
            all_temporary.push(read_end.as_raw_fd());
            all_temporary.push(write_end.as_raw_fd());
        }
        for prepared_redirection in &prepared {
            all_temporary.extend(prepared_redirection.source_fds());
        }

        let mut pids: Vec<Option<Pid>> = vec![None; count];
        let mut statuses = vec![exit::GENERAL; count];
        let mut leader: Option<Pid> = None;

        for index in 0..count {
            let mut actions = Vec::new();
            if index > 0 {
                actions.push(FdAction {
                    src: pipes[index - 1].0.as_raw_fd(),
                    dst: 0,
                });
            }
            if index + 1 < count {
                actions.push(FdAction {
                    src: pipes[index].1.as_raw_fd(),
                    dst: 1,
                });
            }
            actions.extend_from_slice(&prepared[index].actions);

            let group = if self.job_child {
                ProcessGroup::Inherit
            } else if let Some(existing) = leader {
                ProcessGroup::Join(existing)
            } else {
                ProcessGroup::New
            };

            let command = &pipeline.commands[index];
            let external = match &command.kind {
                CommandKind::Simple(simple) => {
                    simple_name_and_args(simple).filter(|(name, _)| !builtins::is_builtin(name))
                }
                _ => None,
            };

            if let Some((name, args)) = external {
                let simple = match &command.kind {
                    CommandKind::Simple(simple) => simple,
                    _ => unreachable!("external stage is simple"),
                };
                let overrides = assignment_overrides(&simple.assignments);
                let plan = match self.plan_external(&name, &args, &overrides) {
                    Ok(plan) => plan,
                    Err(error) => {
                        eprintln!("aush: {}", error.message());
                        statuses[index] = error.exit_code();
                        continue;
                    }
                };
                match process::spawn_with_redirections(
                    plan.program.as_os_str(),
                    &plan.argv,
                    Some(&plan.env),
                    group,
                    &actions,
                ) {
                    Ok(child) => {
                        let pid = child.pid();
                        pids[index] = Some(pid);
                        if matches!(group, ProcessGroup::New) {
                            leader = Some(pid);
                        }
                    }
                    Err(error) => {
                        eprintln!("aush: {}", error.message());
                        statuses[index] = error.exit_code();
                    }
                }
            } else {
                match process::fork_process() {
                    Ok(ForkOutcome::Parent(pid)) => {
                        let _ = process::parent_set_process_group(pid, group);
                        pids[index] = Some(pid);
                        if matches!(group, ProcessGroup::New) {
                            leader = Some(pid);
                        }
                    }
                    Ok(ForkOutcome::Child) => {
                        self.state.background.clear();
                        if let Err(error) = process::child_set_process_group(group) {
                            eprintln!("aush: set process group: {}", io_error_message(&error));
                            process::exit_process(exit::GENERAL);
                        }
                        if let Err(message) = apply_actions_in_child(&actions) {
                            eprintln!("aush: {message}");
                            process::exit_process(exit::GENERAL);
                        }
                        close_temporary_fds(&all_temporary, &actions);
                        let outcome = self.execute_stage_command(command, program);
                        process::exit_process(outcome.status());
                    }
                    Err(error) => {
                        eprintln!("aush: fork: {}", io_error_message(&error));
                        statuses[index] = exit::GENERAL;
                    }
                }
            }
        }

        drop(pipes);
        drop(prepared);

        for index in 0..count {
            if let Some(pid) = pids[index] {
                match wait_for_pid(pid) {
                    Ok(status) => statuses[index] = status_to_exit_code(status),
                    Err(error) => {
                        eprintln!("aush: wait: {}", io_error_message(&error));
                        statuses[index] = exit::GENERAL;
                    }
                }
            }
        }

        ProgramOutcome::Status(statuses[count - 1])
    }

    fn execute_stage_command(&mut self, command: &Command, program: &Program) -> ProgramOutcome {
        match &command.kind {
            CommandKind::Simple(simple) => self.execute_simple_body(simple, program),
            CommandKind::Group(list) | CommandKind::Subshell(list) => {
                self.execute_list(list, program)
            }
        }
    }
}

enum Lookup {
    Builtin,
    External(PathBuf),
}

struct ExternalPlan {
    program: PathBuf,
    argv: Vec<OsString>,
    env: Vec<OsString>,
}

struct SavedFds {
    entries: Vec<(RawFd, Option<OwnedFd>)>,
}

impl SavedFds {
    fn save(targets: &[RawFd], reserve: RawFd) -> io::Result<Self> {
        let mut entries = Vec::with_capacity(targets.len());
        for &target in targets {
            match fd::duplicate_cloexec(target, reserve) {
                Ok(backup) => entries.push((target, Some(backup))),
                Err(error) if error.raw_os_error() == Some(libc::EBADF) => {
                    entries.push((target, None));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Self { entries })
    }

    fn restore(&mut self) {
        for (target, backup) in &mut self.entries {
            match backup {
                Some(backup) => {
                    let _ = fd::apply_action(FdAction {
                        src: backup.as_raw_fd(),
                        dst: *target,
                    });
                }
                None => fd::close_raw(*target),
            }
        }
    }
}

struct PreparedRedirections {
    owned: Vec<OwnedFd>,
    actions: Vec<FdAction>,
}

impl PreparedRedirections {
    fn source_fds(&self) -> Vec<RawFd> {
        self.owned
            .iter()
            .map(|descriptor| descriptor.as_raw_fd())
            .collect()
    }
}

struct AppliedRedirections {
    saved: SavedFds,
    _prepared: PreparedRedirections,
}

impl Drop for AppliedRedirections {
    fn drop(&mut self) {
        self.saved.restore();
    }
}

fn simple_name_and_args(simple: &SimpleCommand) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
    let (first, rest) = simple.words.split_first()?;
    let name = first.literal_bytes();
    let args = rest.iter().map(Word::literal_bytes).collect();
    Some((name, args))
}

fn assignment_overrides(assignments: &[Assignment]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut overrides: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for assignment in assignments {
        let value = assignment.value.literal_bytes();
        if let Some((_, existing)) = overrides
            .iter_mut()
            .find(|(name, _)| name == &assignment.name)
        {
            *existing = value;
        } else {
            overrides.push((assignment.name.clone(), value));
        }
    }
    overrides
}

fn redirection_destination(redirection: &Redirection) -> Result<RawFd, String> {
    let default = match &redirection.kind {
        RedirectionKind::Input(_)
        | RedirectionKind::ReadWrite(_)
        | RedirectionKind::DupInput(_)
        | RedirectionKind::HereDoc { .. } => 0,
        RedirectionKind::Output(_)
        | RedirectionKind::Append(_)
        | RedirectionKind::Clobber(_)
        | RedirectionKind::DupOutput(_) => 1,
    };
    match redirection.fd {
        Some(fd) => i32::try_from(fd).map_err(|_| format!("{fd}: invalid file descriptor")),
        None => Ok(default),
    }
}

fn redirection_target_fds(redirections: &[Redirection]) -> Result<Vec<RawFd>, String> {
    let mut targets = Vec::new();
    for redirection in redirections {
        let destination = redirection_destination(redirection)?;
        if !targets.contains(&destination) {
            targets.push(destination);
        }
    }
    Ok(targets)
}

fn reserve_for(targets: &[RawFd]) -> RawFd {
    let maximum = targets.iter().copied().max().unwrap_or(2);
    maximum.max(2).saturating_add(32).max(16)
}

fn prepare_redirections(
    redirections: &[Redirection],
    program: &Program,
    targets: &[RawFd],
) -> Result<PreparedRedirections, String> {
    let reserve = reserve_for(targets);
    let mut owned = Vec::new();
    let mut actions = Vec::new();

    for redirection in redirections {
        let destination = redirection_destination(redirection)?;
        match &redirection.kind {
            RedirectionKind::Input(word) => {
                let path_bytes = word.literal_bytes();
                let file = fd::open_input(OsStr::from_bytes(&path_bytes)).map_err(|error| {
                    format!(
                        "{}: {}",
                        String::from_utf8_lossy(&path_bytes),
                        io_error_message(&error)
                    )
                })?;
                let descriptor = fd::relocate_file(file, reserve).map_err(|error| {
                    format!("relocate descriptor: {}", io_error_message(&error))
                })?;
                actions.push(FdAction {
                    src: descriptor.as_raw_fd(),
                    dst: destination,
                });
                owned.push(descriptor);
            }
            RedirectionKind::Output(word) | RedirectionKind::Clobber(word) => {
                let path_bytes = word.literal_bytes();
                let file =
                    fd::open_output(OsStr::from_bytes(&path_bytes), false).map_err(|error| {
                        format!(
                            "{}: {}",
                            String::from_utf8_lossy(&path_bytes),
                            io_error_message(&error)
                        )
                    })?;
                let descriptor = fd::relocate_file(file, reserve).map_err(|error| {
                    format!("relocate descriptor: {}", io_error_message(&error))
                })?;
                actions.push(FdAction {
                    src: descriptor.as_raw_fd(),
                    dst: destination,
                });
                owned.push(descriptor);
            }
            RedirectionKind::Append(word) => {
                let path_bytes = word.literal_bytes();
                let file =
                    fd::open_output(OsStr::from_bytes(&path_bytes), true).map_err(|error| {
                        format!(
                            "{}: {}",
                            String::from_utf8_lossy(&path_bytes),
                            io_error_message(&error)
                        )
                    })?;
                let descriptor = fd::relocate_file(file, reserve).map_err(|error| {
                    format!("relocate descriptor: {}", io_error_message(&error))
                })?;
                actions.push(FdAction {
                    src: descriptor.as_raw_fd(),
                    dst: destination,
                });
                owned.push(descriptor);
            }
            RedirectionKind::ReadWrite(word) => {
                let path_bytes = word.literal_bytes();
                let file =
                    fd::open_read_write(OsStr::from_bytes(&path_bytes)).map_err(|error| {
                        format!(
                            "{}: {}",
                            String::from_utf8_lossy(&path_bytes),
                            io_error_message(&error)
                        )
                    })?;
                let descriptor = fd::relocate_file(file, reserve).map_err(|error| {
                    format!("relocate descriptor: {}", io_error_message(&error))
                })?;
                actions.push(FdAction {
                    src: descriptor.as_raw_fd(),
                    dst: destination,
                });
                owned.push(descriptor);
            }
            RedirectionKind::DupInput(word) | RedirectionKind::DupOutput(word) => {
                let bytes = word.literal_bytes();
                if bytes == b"-" {
                    actions.push(FdAction {
                        src: CLOSE_FD,
                        dst: destination,
                    });
                } else {
                    let source = std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|text| text.parse::<i32>().ok())
                        .filter(|value| *value >= 0);
                    let Some(source) = source else {
                        return Err(format!(
                            "{}: ambiguous redirect",
                            String::from_utf8_lossy(&bytes)
                        ));
                    };
                    actions.push(FdAction {
                        src: source,
                        dst: destination,
                    });
                }
            }
            RedirectionKind::HereDoc { body_index, .. } => {
                let body = program.heredoc_body(*body_index);
                let mut file = temp::anonymous_temp_file()
                    .map_err(|error| format!("here-document: {}", io_error_message(&error)))?;
                file.write_all(body)
                    .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
                    .map_err(|error| format!("here-document: {}", io_error_message(&error)))?;
                let descriptor = fd::relocate_file(file, reserve).map_err(|error| {
                    format!("relocate descriptor: {}", io_error_message(&error))
                })?;
                actions.push(FdAction {
                    src: descriptor.as_raw_fd(),
                    dst: destination,
                });
                owned.push(descriptor);
            }
        }
    }

    Ok(PreparedRedirections { owned, actions })
}

fn apply_redirections_temporary(
    redirections: &[Redirection],
    program: &Program,
) -> Result<AppliedRedirections, String> {
    let targets = redirection_target_fds(redirections)?;
    let reserve = reserve_for(&targets);
    let mut saved = SavedFds::save(&targets, reserve)
        .map_err(|error| format!("save descriptors: {}", io_error_message(&error)))?;
    let prepared = prepare_redirections(redirections, program, &targets)?;
    for action in &prepared.actions {
        if let Err(error) = fd::apply_action(*action) {
            saved.restore();
            return Err(format!("{}: {}", action.dst, io_error_message(&error)));
        }
    }
    let mut prepared = prepared;
    prepared.owned.clear();
    Ok(AppliedRedirections {
        saved,
        _prepared: prepared,
    })
}

fn apply_redirections_permanently(
    redirections: &[Redirection],
    program: &Program,
) -> Result<(), String> {
    let targets = redirection_target_fds(redirections)?;
    let prepared = prepare_redirections(redirections, program, &targets)?;
    for action in &prepared.actions {
        if let Err(error) = fd::apply_action(*action) {
            return Err(format!("{}: {}", action.dst, io_error_message(&error)));
        }
    }
    Ok(())
}

fn apply_actions_in_child(actions: &[FdAction]) -> Result<(), String> {
    for action in actions {
        if let Err(error) = fd::apply_action(*action) {
            return Err(format!("{}: {}", action.dst, io_error_message(&error)));
        }
    }
    Ok(())
}

fn close_temporary_fds(temporary: &[RawFd], actions: &[FdAction]) {
    for &descriptor in temporary {
        if descriptor <= 2 {
            continue;
        }
        if actions.iter().any(|action| action.dst == descriptor) {
            continue;
        }
        fd::close_raw(descriptor);
    }
}

/// Runs one CLI invocation and returns the shell exit status.
pub(crate) fn run(invocation: Invocation) -> u8 {
    let Invocation {
        input, interactive, ..
    } = invocation;

    if interactive && matches!(input, InputSource::Stdin) {
        return crate::interactive::run_fallback(interactive);
    }

    let mut shell = Shell::new(interactive);
    match input {
        InputSource::Command(command) => run_command_string(&mut shell, command.into_vec()),
        InputSource::File(path) => {
            let name = path.to_string_lossy().into_owned();
            match std::fs::File::open(&path) {
                Ok(file) => {
                    let mut reader = io::BufReader::new(file);
                    run_stream(&mut shell, &mut reader, &name)
                }
                Err(error) => {
                    eprintln!("aush: {name}: {}", io_error_message(&error));
                    exit::GENERAL
                }
            }
        }
        InputSource::Stdin => {
            let stdin = io::stdin();
            let mut reader = stdin.lock();
            run_stream(&mut shell, &mut reader, "<stdin>")
        }
    }
}

fn run_command_string(shell: &mut Shell, bytes: Vec<u8>) -> u8 {
    let mut reader = io::Cursor::new(bytes);
    run_stream(shell, &mut reader, "<command>")
}

fn run_stream<R: BufRead>(shell: &mut Shell, reader: &mut R, name: &str) -> u8 {
    let mut contents = Vec::new();
    let mut unit_start = 0usize;

    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("aush: read: {}", io_error_message(&error));
                return exit::GENERAL;
            }
        }
        contents.extend_from_slice(&line);

        match syntax::parse(&contents[unit_start..]) {
            syntax::ParseResult::Complete(program) => {
                let initial = shell.current_status();
                match shell.execute_program(&program, initial) {
                    ProgramOutcome::Status(_) => {
                        unit_start = contents.len();
                    }
                    ProgramOutcome::Exit(status) => return status,
                }
            }
            syntax::ParseResult::Incomplete(_) => {}
            syntax::ParseResult::Error(diagnostic) => {
                let diagnostic = diagnostic.with_offset(unit_start);
                let source = Source::new(name.to_string(), contents);
                eprintln!("{}", diagnostic.render(Some(&source)));
                return exit::USAGE;
            }
        }
    }

    if unit_start < contents.len() {
        match syntax::parse(&contents[unit_start..]) {
            syntax::ParseResult::Complete(program) => {
                let initial = shell.current_status();
                match shell.execute_program(&program, initial) {
                    ProgramOutcome::Status(status) | ProgramOutcome::Exit(status) => return status,
                }
            }
            syntax::ParseResult::Incomplete(diagnostic)
            | syntax::ParseResult::Error(diagnostic) => {
                let diagnostic = diagnostic.with_offset(unit_start);
                let source = Source::new(name.to_string(), contents);
                eprintln!("{}", diagnostic.render(Some(&source)));
                return exit::USAGE;
            }
        }
    }

    shell.current_status()
}
