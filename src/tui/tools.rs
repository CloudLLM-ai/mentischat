//! Operator overlays, shortcut help and log filters.
use super::{
    bold, ActivityAction, ActivityOutcome, Dashboard, MailAction, MailOutcome, RoomPrompt,
};
use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    style::Color,
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

#[derive(Clone, Copy)]
pub(super) enum Overlay {
    Mail,
    Activity,
    Help,
}

impl Dashboard {
    /// Attach the daemon's signed operator mailbox.
    #[must_use]
    pub fn with_mail_handler(
        mut self,
        handler: impl FnMut(MailAction) -> Result<MailOutcome, String> + Send + 'static,
    ) -> Self {
        self.mail.set_handler(handler);
        self
    }
    /// Attach the daemon's activity feed and retention controls.
    #[must_use]
    pub fn with_activity_handler(
        mut self,
        handler: impl FnMut(ActivityAction) -> Result<ActivityOutcome, String> + Send + 'static,
    ) -> Self {
        self.activity.set_handler(handler);
        self
    }
    /// Open direct mail and optionally address a message to an agent.
    pub fn open_mail(&mut self, to: Option<String>) {
        self.overlay = Some(Overlay::Mail);
        self.mail.open(to);
    }
    /// Open the live activity feed.
    pub fn open_activity(&mut self) {
        self.overlay = Some(Overlay::Activity);
        self.activity.open();
    }
    pub(super) fn refresh_overlay(&mut self) {
        match self.overlay {
            Some(Overlay::Mail) => self.mail.refresh(),
            Some(Overlay::Activity) => self.activity.refresh(),
            _ => {}
        }
    }
    pub(super) fn overlay_key(&mut self, key: KeyCode, mods: KeyModifiers) {
        let close = match self.overlay {
            Some(Overlay::Mail) => self.mail.on_key(key, mods),
            Some(Overlay::Activity) => self.activity.on_key(key, mods),
            _ => true,
        };
        if close {
            self.overlay = None;
        }
    }
    pub(super) fn draw_overlay(&mut self, f: &mut Frame) {
        match self.overlay {
            Some(Overlay::Mail) => self.mail.draw(f, f.area()),
            Some(Overlay::Activity) => self.activity.draw(f, f.area()),
            Some(Overlay::Help) => {
                let area = f.area();
                f.render_widget(Clear, area);
                let help = " 1 Logs   2 Rooms   3 Stats   e Environment   Tab Focus pane
 M Mail (Agents: selected recipient)   A Activity and expiry sweep
 Agents  most recently seen first   Enter Details   D Remove a gone agent

 Rooms
 J Join   L Leave   Tab or click to type   Enter Inspect latest   a Copy prompt
 Enter sends   Ctrl+J newline   Ctrl+U clear   Esc leaves the box
 n Create: name [description]   Tab switches public/private
 P Pause or resume   D Delete   i Invite   t Token: agent or * [seconds]
 X Revoke token or ID   T Copy join prompt with token
 p/d Promote/demote   K Kick   b/u Ban/unban   x Choose peer or type name
 A kick or a ban asks first: y does it, n or Esc goes back

 Logs   / Search   f Level   Space Pause/resume   Enter Inspect
 Stats  w Time window   Environment  Enter Edit   Space Toggle

 Press any key to close";
                f.render_widget(
                    Paragraph::new(help).wrap(Wrap { trim: false }).block(
                        Block::bordered()
                            .title(" Operator shortcuts ")
                            .border_style(bold(Color::Cyan)),
                    ),
                    area,
                );
            }
            None => {}
        }
    }
    /// Insert bracketed paste as text only. Pasted keystrokes never run commands.
    pub fn on_paste(&mut self, text: &str) {
        if let Some(editor) = &mut self.editor {
            editor.paste(text);
            return;
        }
        if matches!(self.overlay, Some(Overlay::Mail)) {
            self.mail.paste(text);
            return;
        }
        if matches!(self.overlay, Some(Overlay::Activity)) {
            self.activity.paste(text);
            return;
        }
        if self.question.is_some()
            || self.overlay.is_some()
            || self.log_popup.is_some()
            || self.removal.is_some()
            || self.expulsion.is_some()
        {
            return;
        }
        if self.composing() && self.room_prompt.is_none() && self.env_edit.is_none() {
            if let Some(d) = self
                .selected_room
                .as_ref()
                .and_then(|name| self.drafts.get_mut(name))
            {
                d.paste(text);
                self.room_status = None;
            }
            return;
        }
        let input = match self.room_prompt.as_mut() {
            Some(
                RoomPrompt::Invite { input, .. }
                | RoomPrompt::Token { input, .. }
                | RoomPrompt::CreateRoom { input, .. }
                | RoomPrompt::Revoke { input, .. },
            ) => Some(input),
            _ => self.env_edit.as_mut().map(|ed| &mut ed.input),
        };
        if let Some(input) = input {
            let text = text.trim_end_matches(['\r', '\n']);
            if !text.chars().any(char::is_control)
                && text.len().saturating_add(input.len()) <= crate::bus::MAX_BODY_BYTES
            {
                input.push_str(text);
            }
        }
    }

    pub(super) fn apply_log_filter(&mut self) {
        let filter = self.log_filter.to_lowercase();
        self.visible_logs.clear();
        self.visible_logs.extend(
            self.log_source
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    self.log_level
                        .is_none_or(|level| line.split_whitespace().nth(1) == Some(level))
                        && (filter.is_empty() || line.to_lowercase().contains(&filter))
                })
                .map(|(i, _)| i),
        );
    }
    pub(super) fn refilter_logs(&mut self) {
        self.log_scroll = 0;
        self.apply_log_filter();
    }
}

pub(super) type AgentKeyLookup = Box<dyn Fn(&str) -> Option<String> + Send>;

impl Dashboard {
    /// Look up a registered key only when the operator opens an agent's details.
    #[must_use]
    pub fn with_agent_key_lookup(
        mut self,
        lookup: impl Fn(&str) -> Option<String> + Send + 'static,
    ) -> Self {
        self.agent_key = Some(Box::new(lookup));
        self
    }

    pub(super) fn open_agent_details(&mut self) {
        use super::{format_name_version, plain, LogPopup};
        let Some(agent) = self
            .table
            .selected()
            .and_then(|i| self.overview.agents.get(i))
        else {
            return;
        };
        let key = self
            .agent_key
            .as_ref()
            .and_then(|lookup| lookup(&agent.name));
        let rooms: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|room| {
                let member = room
                    .members
                    .iter()
                    .find(|m| m.agent.eq_ignore_ascii_case(&agent.name))?;
                Some(format!(
                    "#{} · {} · {} unread · {}",
                    plain(&room.room),
                    match member.role {
                        Some(crate::bus::Role::Operator) => "operator",
                        Some(crate::bus::Role::Admin) => "admin",
                        Some(_) => "participant",
                        None => "unsigned",
                    },
                    member.unread,
                    plain(member.fingerprint.as_deref().unwrap_or("no pinned key"))
                ))
            })
            .collect();
        let display = |s: Option<&str>| plain(s.unwrap_or("—"));
        let text = format!("{} · {}\nHarness  {}\nModel  {}\n{}\nFingerprint  {}\n{} direct messages queued\nRooms ({})\n{}",
            plain(&agent.name),display(agent.provider.as_deref()),
            display(format_name_version(&agent.harness_name,&agent.harness_version).as_deref()),
            display(format_name_version(&agent.model_name,&agent.model_version).as_deref()),
            display(agent.description.as_deref()),display(key.as_deref()),agent.queued,rooms.len(),rooms.join("\n"));
        self.log_popup = Some(LogPopup {
            label: "Agent details",
            text,
            scroll: 0,
        });
    }
}
