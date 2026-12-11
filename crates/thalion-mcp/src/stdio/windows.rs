use std::{
    io,
    process::{ChildStdin, ChildStdout, Command},
};

use process_wrap::std::{ChildWrapper, CommandWrap, JobObject, KillOnDrop};

use super::wait_for_cleanup;

pub(super) struct ChildGroup(Box<dyn ChildWrapper>);

impl ChildGroup {
    pub(super) fn spawn(command: Command) -> io::Result<Self> {
        let mut command = CommandWrap::from(command);
        command.wrap(KillOnDrop).wrap(JobObject).spawn().map(Self)
    }

    pub(super) fn take_pipes(&mut self) -> io::Result<(ChildStdout, ChildStdin)> {
        let stdout = self
            .0
            .stdout()
            .take()
            .ok_or_else(|| io::Error::other("missing MCP stdout"))?;
        let stdin = self
            .0
            .stdin()
            .take()
            .ok_or_else(|| io::Error::other("missing MCP stdin"))?;
        Ok((stdout, stdin))
    }

    pub(super) fn terminate(&mut self) -> io::Result<()> {
        self.0.start_kill()?;
        wait_for_cleanup(|| Ok(self.0.try_wait()?.is_some()))
    }

    pub(super) fn exited(&mut self) -> io::Result<bool> {
        Ok(self.0.inner_mut().try_wait()?.is_some())
    }
}
