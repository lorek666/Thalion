use serde::Deserialize;
use thalion_core::tool::CancelToken;

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ticket {
    pub session: u32,
    pub revision: u32,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Superseded;
type Result<T> = std::result::Result<T, Superseded>;

pub(crate) struct Editor<Setup, Catalog, Check> {
    session: u32,
    revision: u32,
    open: bool,
    work: CancelToken,
    setup: Option<Setup>,
    catalog: Option<(u32, Catalog)>,
    check: Option<(u32, Check)>,
}

impl<S, C, P> Default for Editor<S, C, P> {
    fn default() -> Self {
        Self {
            session: 0,
            revision: 0,
            open: false,
            work: CancelToken::new(),
            setup: None,
            catalog: None,
            check: None,
        }
    }
}

impl<S: Clone, C: Clone, P> Editor<S, C, P> {
    pub fn open(&mut self) -> Result<u32> {
        let session = self.session.checked_add(1).ok_or(Superseded)?;
        self.work.cancel();
        *self = Self {
            session,
            open: true,
            ..Self::default()
        };
        Ok(session)
    }

    pub fn close(&mut self, session: u32) -> bool {
        if self.open && self.session == session {
            self.work.cancel();
            *self = Self {
                session,
                ..Self::default()
            };
            return true;
        }
        false
    }

    pub fn ready(&mut self, session: u32, setup: S) -> Result<()> {
        if !self.open || session != self.session || self.revision != 0 || self.setup.is_some() {
            return Err(Superseded);
        }
        self.setup = Some(setup);
        Ok(())
    }

    fn advance(&mut self, ticket: Ticket) -> Result<CancelToken> {
        if !self.open || ticket.session != self.session || ticket.revision <= self.revision {
            return Err(Superseded);
        }
        self.work.cancel();
        self.work = CancelToken::new();
        self.revision = ticket.revision;
        Ok(self.work.clone())
    }

    pub fn invalidate(&mut self, ticket: Ticket, retain_catalog: bool) -> Result<()> {
        self.advance(ticket)?;
        self.check = None;
        if !retain_catalog {
            self.catalog = None;
        }
        Ok(())
    }

    pub fn discover(&mut self, ticket: Ticket) -> Result<(S, CancelToken)> {
        let setup = self.setup.clone().ok_or(Superseded)?;
        self.invalidate(ticket, false)?;
        Ok((setup, self.work.clone()))
    }

    fn current(&self, ticket: Ticket) -> bool {
        self.open && self.session == ticket.session && self.revision == ticket.revision
    }

    pub fn found(&mut self, ticket: Ticket, catalog: C) -> Result<()> {
        if !self.current(ticket) {
            return Err(Superseded);
        }
        self.catalog = Some((ticket.revision, catalog));
        Ok(())
    }

    pub fn catalog(&self, session: u32, id: u32) -> Result<&C> {
        self.catalog
            .as_ref()
            .filter(|(number, _)| self.open && session == self.session && *number == id)
            .map(|(_, value)| value)
            .ok_or(Superseded)
    }

    pub fn probe(&mut self, ticket: Ticket, id: u32) -> Result<(C, CancelToken)> {
        let catalog = self.catalog(ticket.session, id)?.clone();
        self.invalidate(ticket, true)?;
        Ok((catalog, self.work.clone()))
    }

    pub fn checked(&mut self, ticket: Ticket, check: P) -> Result<()> {
        if !self.current(ticket) {
            return Err(Superseded);
        }
        self.check = Some((ticket.revision, check));
        Ok(())
    }

    pub fn confirm(&mut self, ticket: Ticket, proof: u32) -> Result<&P> {
        if self.check.as_ref().map(|(id, _)| *id) != Some(proof) {
            return Err(Superseded);
        }
        self.advance(ticket)?;
        self.check
            .as_ref()
            .map(|(_, value)| value)
            .ok_or(Superseded)
    }
}

#[cfg(test)]
mod tests;
