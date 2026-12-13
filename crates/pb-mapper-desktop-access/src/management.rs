//! Grant creation and compare-and-set owner operations. All state changes
//! run under the same lock as admission, release and takeover.
use super::*;
use pb_mapper_desktop_proto::access::{AdminAction, AdminCommand, Administration};

impl State {
    pub(super) fn issue(
        &mut self,
        invitation: &Invitation,
        role: Role,
        manager: bool,
    ) -> io::Result<(u32, Invitation)> {
        self.refresh();
        if !self.enabled
            || !bool::from(
                self.observers
                    .digest
                    .ct_eq(&digest_of(&invitation.token_text())),
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "control is disabled",
            ));
        }
        match role {
            Role::Observer => return Ok((0, invitation.clone())),
            Role::Owner if self.owners.len() >= MAX_OWNERS => {
                return Err(io::Error::other("owner limit reached"));
            }
            Role::Agent
                if (self.owner.is_some() && self.shared.is_none()) || !self.retiring.is_empty() =>
            {
                return Err(io::Error::other(
                    "release the current grant before issuing another",
                ));
            }
            _ => {}
        }
        let mut raw = [0; 32];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(io::Error::other)?;
        let participant = self.next;
        let grant = Grant::new(participant, role, &URL_SAFE_NO_PAD.encode(raw), manager);
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("participant limit"))?;
        if role == Role::Owner {
            self.owners.push(grant);
        } else {
            grant.reserve(&self.operators)?;
            if self.agents.is_empty() {
                self.last_tasks = None;
            } else {
                for member in self.agents.iter().chain(std::iter::once(&grant)) {
                    member.require_target.store(true, Ordering::Release);
                }
            }
            self.revision += 1;
            if self.agents.is_empty() {
                self.turn_revision = self.revision;
            }
            self.agents.push(grant);
        }
        Ok((participant, invitation.with_grant(raw, role)))
    }

    fn apply_admin(
        &mut self,
        grant: &Grant,
        action: AdminAction,
        invitation: &Invitation,
        reply: &mut Administration,
    ) -> Option<Arc<Grant>> {
        match action {
            AdminAction::Status => reply.outcome = Outcome::Current,
            _ if self.owner.is_some_and(|id| id != grant.id) => reply.outcome = Outcome::Denied,
            AdminAction::RevokeAgent { participant } => {
                if let Some(index) = self.agents.iter().position(|a| a.id == participant) {
                    let retiring = self.agents[index].clone();
                    self.retire(index);
                    self.refresh_shared();
                    reply.participant = Some(participant);
                    reply.outcome = Outcome::Pending;
                    return Some(retiring);
                }
            }
            _ if !grant.manager => reply.outcome = Outcome::Denied,
            AdminAction::SetLimits { limits } => {
                if self.operators.set_limits(limits).is_ok() {
                    self.revision += 1;
                    reply.outcome = Outcome::Applied;
                }
            }
            AdminAction::InviteAgent => {
                if let Ok((participant, invitation)) = self.issue(invitation, Role::Agent, false) {
                    reply.participant = Some(participant);
                    reply.invitation = Some(invitation.encode());
                    reply.outcome = Outcome::Applied;
                }
            }
        }
        None
    }
}

impl Permit {
    /// The authenticated invitation chooses the owner. The request can
    /// never choose its caller, create another owner or authorize itself.
    pub async fn administer(
        &self,
        command: AdminCommand,
        invitation: &Invitation,
    ) -> Option<Administration> {
        let grant = &self.0.grant;
        let authority = &self.0.authority;
        let (mut result, old) = {
            let mut state = authority.0.lock();
            state.refresh();
            if self.0.channel != Channel::Management
                || grant.role != Role::Owner
                || !grant.live()
                || !state.enabled
            {
                return None;
            }
            let mut result = Administration {
                request: command.request,
                outcome: Outcome::Conflict,
                access: state.view(grant),
                manager: grant.manager,
                roster: state.operators.roster(),
                participant: None,
                invitation: None,
            };
            if command.action != AdminAction::Status
                && (command.request == 0 || command.expected != state.revision)
            {
                return Some(result);
            }
            // Every successful mutation consumes its revision. A duplicate
            // cannot mint another invitation or recover a bearer from history.
            let old = state.apply_admin(grant, command.action, invitation, &mut result);
            result.access = state.view(grant);
            result.roster = state.operators.roster();
            (result, old)
        };
        if let Some(old) = old {
            wait_for_cleanup(vec![old.clone()]).await;
            let mut state = authority.0.lock();
            state.refresh();
            if !grant.live() || !state.enabled {
                return None;
            }
            result.outcome = old.cleanup_outcome();
            result.access = state.view(grant);
            result.roster = state.operators.roster();
        }
        Some(result)
    }
}
