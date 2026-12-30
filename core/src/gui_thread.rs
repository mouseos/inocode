//! What the screens ask for beside a thread's turns: terminals in the side
//! panel, threads marked read or put in a section, emptying the memory, the
//! plugin catalogs, pausing a goal, and allowing a call the reviewer refused
//! (docs/evidence/gui-thread-features.md).

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::conversation::{Body, Message, Speaker};
use crate::store::SessionId;
use crate::{goal, plugins, shell, unknown_thread, Activity, Core, ErrorInfo};

/// The kind of the harness message that tells the model the person
/// allowed a refused call.
const ALLOWED_KIND: &str = "review-allowed";

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn plugin_error(message: String) -> ErrorInfo {
    ErrorInfo::new("plugins", message)
}

impl Core {
    fn logs(&self) -> Result<PathBuf, ErrorInfo> {
        Ok(self.store()?.files_folder().join("logs"))
    }

    fn notify(&self, thread: SessionId, event: &'static str, params: Value) {
        let _ = self
            .activity
            .send((thread, Activity::Notify { event, params }));
    }

    /// `process/spawn`: a terminal of the side panel, running `argv` in
    /// `folder`, outside the sandbox and outside any thread.
    pub async fn start_terminal(
        &self,
        handle: &str,
        argv: Vec<String>,
        folder: PathBuf,
        env: Vec<(String, String)>,
        size: (u16, u16),
    ) -> Result<Value, ErrorInfo> {
        if !folder.is_dir() {
            return Err(invalid(format!("{} is not a folder", folder.display())));
        }
        let start = shell::TerminalStart {
            handle: handle.to_string(),
            argv,
            folder,
            env,
            rows: size.0,
            columns: size.1,
        };
        shell::start_terminal(&self.logs()?, start, self.activity.clone())
            .map_err(|message| ErrorInfo::new("process_failed", message))?;
        Ok(json!({ "processHandle": handle }))
    }

    /// `process/writeStdin`: types the bytes `encoded` in base64 into a terminal.
    pub async fn write_terminal(&self, handle: &str, encoded: &str) -> Result<Value, ErrorInfo> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| invalid("\"deltaBase64\" is not base64"))?;
        let written = bytes.len();
        shell::write_terminal(&self.logs()?, handle, bytes)
            .await
            .map_err(|message| ErrorInfo::new("process_failed", message))?;
        Ok(json!({ "written": written }))
    }

    pub async fn resize_terminal(
        &self,
        handle: &str,
        size: (u16, u16),
    ) -> Result<Value, ErrorInfo> {
        shell::resize_terminal(&self.logs()?, handle, size.0, size.1)
            .map_err(|message| ErrorInfo::new("process_failed", message))?;
        Ok(json!({}))
    }

    pub async fn kill_terminal(&self, handle: &str) -> Result<Value, ErrorInfo> {
        shell::kill_terminal(&self.logs()?, handle)
            .map_err(|message| ErrorInfo::new("process_failed", message))?;
        Ok(json!({}))
    }

    /// `thread/readState/update`: marks `thread` read or unread; with
    /// `expected`, only while that is still its revision.
    pub async fn mark_read(
        &self,
        thread: SessionId,
        read: bool,
        expected: Option<String>,
    ) -> Result<Value, ErrorInfo> {
        let revision = self.store()?.mark_read(thread, read, expected).await?;
        let params = json!({ "threadId": thread.0.to_string(), "revision": revision });
        self.notify(thread, "thread_readState_changed", params);
        Ok(json!({ "revision": revision, "unread": !read }))
    }

    /// `threadSection/list`.
    pub async fn sections(&self) -> Result<Value, ErrorInfo> {
        let sections = self.store()?.sections().await?;
        let data: Vec<Value> = sections
            .iter()
            .map(|section| json!({ "id": section.section_id.to_string(), "name": section.name }))
            .collect();
        Ok(json!({ "data": data }))
    }

    /// `threadSection/create`.
    pub async fn create_section(&self, name: &str) -> Result<Value, ErrorInfo> {
        let section = self.store()?.create_section(name).await?;
        Ok(json!({ "section": { "id": section.section_id.to_string(), "name": section.name } }))
    }

    /// `thread/section/move`: puts `thread` in `section`, or in none.
    pub async fn move_to_section(
        &self,
        thread: SessionId,
        section: Option<i64>,
    ) -> Result<Value, ErrorInfo> {
        let moved = self.store()?.move_to_section(thread, section).await?;
        let params = json!({
            "threadId": thread.0.to_string(),
            "sectionId": section.map(|id| id.to_string()),
        });
        self.notify(thread, "thread_section_changed", params);
        Ok(json!({
            "section": moved.map(|section| json!({
                "id": section.section_id.to_string(),
                "name": section.name,
            })),
        }))
    }

    /// `memory/reset`: deletes every lesson and method the agent recorded,
    /// in every project.
    pub async fn reset_memory(&self) -> Result<Value, ErrorInfo> {
        let deleted = self.store()?.reset_memory().await?;
        Ok(json!({ "deleted": deleted }))
    }

    /// `plugin/list`: every catalog with its plugins.
    pub async fn marketplaces(&self) -> Result<Value, ErrorInfo> {
        Ok(plugins::marketplaces(&plugins::folder(self.store()?)).await)
    }

    /// `marketplace/add`.
    pub async fn add_catalog(&self, source: &str) -> Result<Value, ErrorInfo> {
        let name = plugins::add_catalog(&plugins::folder(self.store()?), source)
            .await
            .map_err(plugin_error)?;
        Ok(json!({ "name": name }))
    }

    /// `marketplace/remove`.
    pub async fn remove_catalog(&self, name: &str) -> Result<Value, ErrorInfo> {
        plugins::remove_catalog(&plugins::folder(self.store()?), name)
            .await
            .map_err(plugin_error)?;
        Ok(json!({ "removed": name }))
    }

    /// `marketplace/upgrade`: fetches every catalog again, or the one named `only`.
    pub async fn upgrade_catalogs(&self, only: Option<&str>) -> Result<Value, ErrorInfo> {
        let unavailable = plugins::upgrade_catalogs(&plugins::folder(self.store()?), only).await;
        Ok(json!({ "unavailable": unavailable }))
    }

    /// Sets the active goal of `thread` aside; the running turn ends at its
    /// next check, as when it is stopped, and the goal is kept.
    pub async fn pause_goal(&self, thread: SessionId) -> Result<goal::Goal, ErrorInfo> {
        self.change_goal(thread, goal::State::Active, goal::State::Paused)
            .await
    }

    /// Makes the paused goal of `thread` active again; the next turn works
    /// on it.
    pub async fn resume_goal(&self, thread: SessionId) -> Result<goal::Goal, ErrorInfo> {
        self.change_goal(thread, goal::State::Paused, goal::State::Active)
            .await
    }

    async fn change_goal(
        &self,
        thread: SessionId,
        from: goal::State,
        to: goal::State,
    ) -> Result<goal::Goal, ErrorInfo> {
        let mut goal = self
            .goal(thread)
            .await?
            .ok_or_else(|| invalid("this thread has no goal"))?;
        if goal.state == to {
            return Ok(goal);
        }
        if goal.state != from {
            return Err(invalid("the goal has ended; set a new one"));
        }
        goal.state = to;
        goal::save(self.store()?, thread, &goal).await?;
        Ok(goal)
    }

    /// A goal as the GUI shows it: its objective and status, the tokens it
    /// used and the seconds its work has taken so far.
    pub async fn goal_view(
        &self,
        thread: SessionId,
        goal: &goal::Goal,
    ) -> Result<Value, ErrorInfo> {
        let span = self.store()?.span(thread, goal.from_seq).await?;
        let elapsed = span.map_or(0, |(first, last)| {
            let end = match self.turn_running(thread) && goal.is_active() {
                true => crate::store::now(),
                false => last,
            };
            (end - first).max(0)
        });
        Ok(json!({
            "objective": goal.objective,
            "status": goal.state,
            "tokensUsed": goal.tokens,
            "timeUsedSeconds": elapsed / 1000,
        }))
    }

    /// `thread/approveGuardianDeniedActionById` and `/approve`: allows the
    /// call the reviewer refused (`id`, or the latest one not yet allowed)
    /// in `thread` from now on, and tells the model it may run it: at once
    /// when a turn runs, else with the next turn.
    pub async fn approve_denied(
        &self,
        thread: SessionId,
        id: Option<i64>,
    ) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        let denial = store.denial(thread, id).await?.ok_or_else(|| match id {
            Some(id) => invalid(format!(
                "no call the reviewer refused has the id {id} in this thread"
            )),
            None => invalid("no call the reviewer refused waits to be allowed in this thread"),
        })?;
        if !store.approve_denial(denial.denial_id).await? {
            return Err(invalid(format!(
                "the refused call {} was already allowed",
                denial.denial_id
            )));
        }
        store
            .allow(thread, None, &denial.tool, &denial.arguments)
            .await?;
        let decided = crate::operations::Decided {
            scope: Some("thread"),
            place: Some(crate::operations::place()),
            ..crate::operations::Decided::new(
                crate::operations::By::Person,
                true,
                denial.reason.as_str(),
            )
        };
        let target = crate::turn::guarded_target(&denial.arguments);
        store
            .record_operation(thread, &denial.tool, &target, "allowed", decided)
            .await?;
        let call = format!("{} with the arguments {}", denial.tool, denial.arguments);
        let steered = self.steer(
            thread,
            format!(
                "I allow the call the reviewer refused: {call}. Run it again if the task still \
                 needs it; it will not be reviewed."
            ),
        );
        if !steered {
            let told = Message {
                id: "review-allowed".to_string(),
                body: Body::User {
                    from: Speaker::Harness(ALLOWED_KIND.to_string()),
                    parts: vec![format!(
                        "The person allowed the call the reviewer refused: {call}. Run it again \
                         if the task still needs it; it will not be reviewed."
                    )],
                    images: Vec::new(),
                },
            };
            store.append(thread, vec![told]).await?;
        }
        Ok(json!({
            "reviewId": denial.denial_id.to_string(),
            "tool": denial.tool,
            "arguments": denial.arguments,
            "told": if steered { "turn" } else { "thread" },
        }))
    }
}
