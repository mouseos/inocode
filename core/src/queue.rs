//! Messages the person lines up while a turn runs; each is sent as a turn
//! of its own once the turn before it ends (docs/evidence/message-queue.md).

use std::sync::Arc;

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::store::{Queued, SessionId};
use crate::{turn, unknown_thread, Activity, Claim, Core, ErrorInfo};

fn no_such_message(id: i64) -> ErrorInfo {
    ErrorInfo::new(
        "invalid_params",
        format!("no message {id} is queued in this thread"),
    )
}

impl Core {
    /// `thread/queue/list`: the messages queued in `thread`, in the order
    /// they are sent.
    pub async fn queue(&self, thread: SessionId) -> Result<Vec<Queued>, ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        store.queue(thread).await
    }

    /// `thread/queue/add`: lines `prompt` up as the last queued message of
    /// `thread`, and sends the first one at once when no turn runs. `files`
    /// holds the `attachments` and `mentions` sent with it, read when its
    /// turn begins. Its id and the queue as it then is.
    pub async fn add_to_queue(
        self: &Arc<Self>,
        thread: SessionId,
        prompt: String,
        files: Option<serde_json::Value>,
    ) -> Result<(i64, Vec<Queued>), ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        if store.is_archived(thread).await? {
            return Err(crate::archived_thread());
        }
        crate::attach::Requested::parse(files.as_ref())?;
        let files = files.map(|files| files.to_string());
        let (id, queue) = {
            let _held = self.queue_lock.lock().await;
            let id = store.add_to_queue(thread, prompt, files).await?;
            (id, self.announce_queue(thread).await?)
        };
        self.send_unasked(thread).await;
        Ok((id, queue))
    }

    /// `thread/queue/update`: writes the queued message `id` anew.
    pub async fn update_queued(
        &self,
        thread: SessionId,
        id: i64,
        prompt: String,
    ) -> Result<Vec<Queued>, ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        let _held = self.queue_lock.lock().await;
        if !store.update_queued(thread, id, prompt).await? {
            return Err(no_such_message(id));
        }
        self.announce_queue(thread).await
    }

    /// `thread/queue/delete`: takes the queued message `id` out.
    pub async fn delete_queued(
        &self,
        thread: SessionId,
        id: i64,
    ) -> Result<Vec<Queued>, ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        let _held = self.queue_lock.lock().await;
        if !store.delete_queued(thread, id).await? {
            return Err(no_such_message(id));
        }
        self.announce_queue(thread).await
    }

    /// `thread/queue/reorder`: sends the queued messages in the order of
    /// `ids`, which must be exactly the ids queued.
    pub async fn reorder_queue(
        &self,
        thread: SessionId,
        ids: Vec<i64>,
    ) -> Result<Vec<Queued>, ErrorInfo> {
        let store = self.store()?;
        if !store.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        let _held = self.queue_lock.lock().await;
        if !store.reorder_queue(thread, ids).await? {
            return Err(ErrorInfo::new(
                "invalid_params",
                "\"queue_ids\" must name every queued message of this thread exactly once",
            ));
        }
        self.announce_queue(thread).await
    }

    /// `thread/queue/start`: sends the first queued message of `thread` as
    /// a turn now; `false` when nothing is queued or a turn runs.
    pub async fn start_queue(self: &Arc<Self>, thread: SessionId) -> Result<bool, ErrorInfo> {
        if !self.store()?.session_exists(thread).await? {
            return Err(unknown_thread());
        }
        self.send_queued(thread).await
    }

    /// Called once a turn of `thread` has ended and [`Self::end_turn`]
    /// released it: a turn that completed or stopped at the length limit
    /// is followed by the first queued message. After an interrupted or
    /// failed turn the queue waits for `thread/queue/start` or the next
    /// `thread/queue/add`. The task gives why the message could not be
    /// sent, for a connection that does not watch the thread.
    pub fn after_turn(
        self: &Arc<Self>,
        thread: SessionId,
        ending: &turn::Ending,
    ) -> JoinHandle<Option<ErrorInfo>> {
        let sends = matches!(ending, turn::Ending::Completed | turn::Ending::Length);
        let core = Arc::clone(self);
        tokio::spawn(async move {
            match sends {
                true => core.send_unasked(thread).await,
                false => None,
            }
        })
    }

    /// Sends the first queued message with no request to answer: a failure
    /// leaves it queued, and is told to those watching the thread and
    /// returned.
    async fn send_unasked(self: &Arc<Self>, thread: SessionId) -> Option<ErrorInfo> {
        let error = self.send_queued(thread).await.err()?;
        let _ = self
            .activity
            .send((thread, Activity::QueueFailed(error.clone())));
        Some(error)
    }

    /// The queue of `thread`, sent to those watching it.
    async fn announce_queue(&self, thread: SessionId) -> Result<Vec<Queued>, ErrorInfo> {
        let queue = self.store()?.queue(thread).await?;
        let _ = self.activity.send((thread, Activity::Queue(queue.clone())));
        Ok(queue)
    }

    /// Claims `thread` and takes its first queued message to run as a turn
    /// in the background, all under the queue's lock: a message is taken
    /// only once the claim holds, so a running turn or a concurrent call
    /// leaves it queued.
    async fn send_queued(self: &Arc<Self>, thread: SessionId) -> Result<bool, ErrorInfo> {
        let store = self.store()?;
        let _held = self.queue_lock.lock().await;
        let Some(first) = store.queue(thread).await?.into_iter().next() else {
            return Ok(false);
        };
        if self.turn_running(thread) {
            return Ok(false);
        }
        let files = store.queued_files(first.queue_id).await?;
        let files: Option<serde_json::Value> = files
            .map(|files| serde_json::from_str(&files))
            .transpose()
            .map_err(|error| ErrorInfo::new("store", error.to_string()))?;
        let requested = crate::attach::Requested::parse(files.as_ref())?;
        let prompt = self
            .turn_prompt(thread, first.prompt, None, requested)
            .await?;
        let claim = match self.begin_turn(thread).await {
            Ok(claim) => claim,
            Err(error) if error.code == "turn_running" => return Ok(false),
            Err(error) => return Err(error),
        };
        // Read once the turn is claimed, as for `turn/start`.
        let approvals = match self.thread_mode(thread).await {
            Ok(mode) => turn::Approvals {
                mode: mode.unwrap_or_default(),
            },
            Err(error) => {
                self.end_turn(thread);
                return Err(error);
            }
        };
        if let Err(error) = store.delete_queued(thread, first.queue_id).await {
            self.end_turn(thread);
            return Err(error);
        }
        if let Err(error) = self.announce_queue(thread).await {
            self.end_turn(thread);
            return Err(error);
        }
        self.run_queued(thread, prompt, approvals, claim);
        Ok(true)
    }

    /// Runs a queued message as a turn no connection asked for: its events
    /// reach the screens through `thread/subscribe` only.
    fn run_queued(
        self: &Arc<Self>,
        thread: SessionId,
        prompt: turn::Prompt,
        approvals: turn::Approvals,
        claim: Claim,
    ) {
        let core = Arc::clone(self);
        tokio::spawn(async move {
            // No connection can cancel it: the sender is dropped, so only
            // `turn/interrupt` stops it. Its events are only teed to the
            // watchers, so nothing reads `events`.
            let (_, cancel) = watch::channel(false);
            let (events, _) = mpsc::channel(1);
            let outcome = core
                .run_turn(thread, prompt, approvals, claim, cancel, events)
                .await;
            core.end_turn(thread);
            core.after_turn(thread, &outcome.ending);
        });
    }
}
