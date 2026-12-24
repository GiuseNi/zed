use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, AssistantMessageChunk, ElicitationStatus,
    PermissionRequestId, ThreadStatus, ToolCallStatus,
};
use futures::StreamExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use futures::future::Either;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Global, Subscription, Task, WeakEntity,
    actions,
};
use http_client::{AsyncBody, HttpClient, StatusCode};
use remote_control::{
    ActionError, ActionReply, ActionRequest, Config, ConversationStatus, ConversationSummary,
    EntriesUpdate, EntryKind, EntrySnapshot, Hub, NotificationWatcher, Pairing, PermissionPrompt,
    PushNotification, PushNotifications, RemoteAction, RemoteControlServer, ToolGroup,
    ToolSnapshot, ToolStatus,
};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::notifications::simple_message_notification::MessageNotification;
use workspace::notifications::{NotificationId, show_app_notification};

use crate::AgentPanel;
use crate::conversation_view::{GroupedKind, ThreadView};

actions!(
    remote_control,
    [
        /// Starts the remote control, so a paired phone can follow and steer the agent panel.
        Enable,
        /// Stops the remote control.
        Disable,
        /// Shows a one-time code to pair a phone with the remote control.
        PairDevice,
        /// Unpairs every phone from the remote control.
        UnpairAllDevices,
    ]
);

/// Snapshots are rebuilt at most this often, which also batches streamed text.
const REFRESH_INTERVAL: Duration = Duration::from_millis(300);
/// With no phone asking for data, Zed stops building snapshots after this long.
const IDLE_AFTER: Duration = Duration::from_secs(90);
/// The page keeps a long poll open, renewed at least every 25 seconds while it is on screen:
/// with no request for this long, the phone is not looking and notifications are worth sending.
const PHONE_AWAY_AFTER: Duration = Duration::from_secs(40);
/// With the phone away, statuses are only needed for notifications, so check them less often.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);
const PUSH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ENTRY_TEXT_CHARS: usize = 20_000;
const MAX_TITLE_CHARS: usize = 200;

struct GlobalRemoteControl(Entity<RemoteControlBridge>);

impl Global for GlobalRemoteControl {}

struct RemoteControlNotification;

pub fn init(cx: &mut App) {
    let directory = paths::data_dir().join("remote_control");
    let config = Config::load(&directory).unwrap_or_else(|error| {
        log::error!("remote control: {error:#}");
        Config::default()
    });
    let bridge = cx.new(|_| RemoteControlBridge {
        directory,
        pairing: None,
        push: None,
        watcher: NotificationWatcher::default(),
        last_watch: None,
        state: BridgeState::Stopped,
        tracked: HashMap::new(),
    });
    cx.set_global(GlobalRemoteControl(bridge.clone()));

    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|_, _: &Enable, _, cx| {
            update_bridge(cx, |bridge, cx| bridge.enable(true, false, cx));
        });
        workspace.register_action(|_, _: &Disable, _, cx| {
            update_bridge(cx, |bridge, cx| bridge.disable(cx));
        });
        workspace.register_action(|_, _: &PairDevice, _, cx| {
            update_bridge(cx, |bridge, cx| bridge.pair_device(cx));
        });
        workspace.register_action(|_, _: &UnpairAllDevices, _, cx| {
            update_bridge(cx, |bridge, cx| bridge.unpair_all(cx));
        });
    })
    .detach();

    if config.enabled {
        bridge.update(cx, |bridge, cx| bridge.enable(false, false, cx));
    }
}

fn update_bridge(
    cx: &mut App,
    update: impl FnOnce(&mut RemoteControlBridge, &mut Context<RemoteControlBridge>),
) {
    let Some(bridge) = cx
        .try_global::<GlobalRemoteControl>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    bridge.update(cx, update);
}

fn notify(message: String, cx: &mut App) {
    show_app_notification(
        NotificationId::unique::<RemoteControlNotification>(),
        cx,
        move |cx| cx.new(|cx| MessageNotification::new(message.clone(), cx)),
    );
}

enum BridgeState {
    Stopped,
    Starting {
        _task: Task<()>,
    },
    Running {
        hub: Arc<Hub>,
        server: RemoteControlServer,
        _refresh_task: Task<()>,
        _action_task: Task<()>,
    },
}

struct RemoteControlBridge {
    directory: PathBuf,
    pairing: Option<Arc<Pairing>>,
    push: Option<Arc<PushNotifications>>,
    watcher: NotificationWatcher,
    last_watch: Option<Instant>,
    state: BridgeState,
    tracked: HashMap<String, TrackedConversation>,
}

struct TrackedConversation {
    window: AnyWindowHandle,
    thread_view: WeakEntity<ThreadView>,
    thread: WeakEntity<AcpThread>,
    dirty_entries: BTreeSet<usize>,
    needs_reset: bool,
    sent_len: usize,
    errored: bool,
    _subscription: Subscription,
}

struct FoundConversation {
    id: String,
    window: AnyWindowHandle,
    thread_view: Entity<ThreadView>,
    thread: Entity<AcpThread>,
    project: String,
}

impl RemoteControlBridge {
    fn pairing(&mut self) -> anyhow::Result<Arc<Pairing>> {
        if let Some(pairing) = &self.pairing {
            return Ok(pairing.clone());
        }
        let pairing = Arc::new(Pairing::load(&self.directory)?);
        self.pairing = Some(pairing.clone());
        Ok(pairing)
    }

    fn push(&mut self) -> anyhow::Result<Arc<PushNotifications>> {
        if let Some(push) = &self.push {
            return Ok(push.clone());
        }
        let push = Arc::new(PushNotifications::load(&self.directory)?);
        self.push = Some(push.clone());
        Ok(push)
    }

    fn save_enabled(&self, enabled: bool) {
        let mut config = Config::load(&self.directory).unwrap_or_else(|error| {
            log::error!("remote control: {error:#}");
            Config::default()
        });
        config.enabled = enabled;
        if let Err(error) = config.save(&self.directory) {
            log::error!("remote control: {error:#}");
        }
    }

    /// `then_pair` shows a pairing code once the server is up.
    fn enable(&mut self, announce: bool, then_pair: bool, cx: &mut Context<Self>) {
        match self.state {
            BridgeState::Running { .. } => {
                if then_pair {
                    self.show_pairing_code(cx);
                } else if announce {
                    notify("Il remote control è già attivo.".to_string(), cx);
                }
                return;
            }
            BridgeState::Starting { .. } => return,
            BridgeState::Stopped => {}
        }
        let pairing = match self.pairing() {
            Ok(pairing) => pairing,
            Err(error) => {
                log::error!("remote control: {error:#}");
                notify(
                    format!(
                        "Remote control: impossibile leggere i dispositivi abbinati ({error})."
                    ),
                    cx,
                );
                return;
            }
        };
        let push = match self.push() {
            Ok(push) => push,
            Err(error) => {
                log::error!("remote control: {error:#}");
                notify(
                    format!("Remote control: impossibile leggere le notifiche ({error})."),
                    cx,
                );
                return;
            }
        };
        let config = Config::load(&self.directory).unwrap_or_else(|error| {
            log::error!("remote control: {error:#}");
            Config::default()
        });
        let port = config.port;
        let hub = Arc::new(Hub::new());
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        let start = cx.background_spawn({
            let hub = hub.clone();
            async move { RemoteControlServer::start(port, hub, pairing, push, sender) }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = start.await;
            this.update(cx, |this, cx| {
                this.finish_enable(result, hub, receiver, announce, then_pair, port, cx)
            })
            .ok();
        });
        self.state = BridgeState::Starting { _task: task };
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_enable(
        &mut self,
        result: anyhow::Result<RemoteControlServer>,
        hub: Arc<Hub>,
        receiver: UnboundedReceiver<ActionRequest>,
        announce: bool,
        then_pair: bool,
        port: u16,
        cx: &mut Context<Self>,
    ) {
        let server = match result {
            Ok(server) => server,
            Err(error) => {
                self.state = BridgeState::Stopped;
                log::error!("remote control: {error:#}");
                notify(
                    format!(
                        "Remote control: impossibile usare la porta {port}. È forse già in uso? \
                         Puoi cambiarla in {}.",
                        Config::path(&self.directory).display()
                    ),
                    cx,
                );
                return;
            }
        };
        self.save_enabled(true);
        let refresh_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            }
        });
        let action_task = cx.spawn(async move |this, cx| {
            let mut receiver = receiver;
            while let Some(request) = receiver.next().await {
                let reply = this
                    .update(cx, |this, cx| this.apply_action(request.action, cx))
                    .unwrap_or_else(|_| {
                        Err(ActionError::Failed("Zed si sta chiudendo.".to_string()))
                    });
                if request.reply.send(reply).is_err() {
                    log::debug!("remote control: a request timed out before Zed answered");
                }
            }
        });
        self.state = BridgeState::Running {
            hub,
            server,
            _refresh_task: refresh_task,
            _action_task: action_task,
        };
        if then_pair {
            self.show_pairing_code(cx);
        } else if announce {
            notify(
                format!(
                    "Remote control attivo su http://127.0.0.1:{port}. Per l'iPhone, sul PC \
                     esegui una volta «tailscale serve --bg http://127.0.0.1:{port}», poi \
                     «remote control: pair device»."
                ),
                cx,
            );
        }
    }

    fn disable(&mut self, cx: &mut Context<Self>) {
        let was_active = !matches!(self.state, BridgeState::Stopped);
        self.stop();
        self.save_enabled(false);
        if was_active {
            notify("Remote control spento.".to_string(), cx);
        }
    }

    fn stop(&mut self) {
        if let BridgeState::Running { hub, .. } = &self.state {
            hub.close();
        }
        self.state = BridgeState::Stopped;
        self.tracked.clear();
        self.watcher = NotificationWatcher::default();
        self.last_watch = None;
    }

    fn pair_device(&mut self, cx: &mut Context<Self>) {
        self.enable(false, true, cx);
    }

    fn show_pairing_code(&mut self, cx: &mut Context<Self>) {
        let port = match &self.state {
            BridgeState::Running { server, .. } => server.port(),
            _ => return,
        };
        let pairing = match self.pairing() {
            Ok(pairing) => pairing,
            Err(error) => {
                notify(format!("Remote control: {error}"), cx);
                return;
            }
        };
        let code = pairing.start_pairing();
        notify(
            format!(
                "Codice di abbinamento: {code}\nVale 5 minuti e una volta sola. Aprilo \
                 nell'app Zed Remote sull'iPhone (indirizzo di tailscale serve verso la \
                 porta {port})."
            ),
            cx,
        );
    }

    fn unpair_all(&mut self, cx: &mut Context<Self>) {
        let pairing = match self.pairing() {
            Ok(pairing) => pairing,
            Err(error) => {
                notify(format!("Remote control: {error}"), cx);
                return;
            }
        };
        let removed_subscriptions = self.push().and_then(|push| push.remove_all());
        match pairing.unpair_all().and(removed_subscriptions) {
            Ok(()) => notify("Tutti i dispositivi sono stati scollegati.".to_string(), cx),
            Err(error) => {
                log::error!("remote control: {error:#}");
                notify(
                    format!("Remote control: impossibile scollegare i dispositivi ({error})."),
                    cx,
                );
            }
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let hub = match &self.state {
            BridgeState::Running { hub, .. } => hub.clone(),
            _ => return,
        };
        let phone_active = !hub.is_idle(IDLE_AFTER);
        let watching = self
            .push
            .as_ref()
            .is_some_and(|push| push.has_subscriptions());
        if !watching {
            self.watcher = NotificationWatcher::default();
            self.last_watch = None;
        }
        let now = Instant::now();
        let watch_due = watching
            && self.last_watch.is_none_or(|last_watch| {
                now.saturating_duration_since(last_watch) >= WATCH_INTERVAL
            });
        if !phone_active && !watch_due {
            return;
        }

        let found = collect_conversations(cx);
        self.tracked
            .retain(|id, _| found.iter().any(|conversation| &conversation.id == id));
        let mut summaries = Vec::with_capacity(found.len());
        for conversation in &found {
            if !self.tracked.contains_key(&conversation.id) {
                let id = conversation.id.clone();
                let subscription = cx.subscribe(
                    &conversation.thread,
                    move |this, thread, event: &AcpThreadEvent, cx| {
                        this.on_thread_event(&id, &thread, event, cx);
                    },
                );
                self.tracked.insert(
                    conversation.id.clone(),
                    TrackedConversation {
                        window: conversation.window,
                        thread_view: conversation.thread_view.downgrade(),
                        thread: conversation.thread.downgrade(),
                        dirty_entries: BTreeSet::new(),
                        needs_reset: true,
                        sent_len: 0,
                        errored: false,
                        _subscription: subscription,
                    },
                );
            }
            let errored = self
                .tracked
                .get(&conversation.id)
                .is_some_and(|tracked| tracked.errored);
            summaries.push(conversation_summary(conversation, errored, cx));
        }
        if watching {
            self.last_watch = Some(now);
            let notifications = self.watcher.observe(&summaries, now);
            if !notifications.is_empty() && hub.is_idle(PHONE_AWAY_AFTER) && !zed_is_focused(cx) {
                for notification in notifications {
                    self.send_notification(notification, cx);
                }
            }
        }
        // Kept current even with the phone away: a tapped notification may open a conversation
        // that started after the phone's last request.
        hub.set_conversations(summaries);
        if !phone_active {
            return;
        }

        for (id, tracked) in &mut self.tracked {
            let Some(thread) = tracked.thread.upgrade() else {
                continue;
            };
            let entries = thread.read(cx).entries();
            let len = entries.len();
            if !tracked.needs_reset && tracked.dirty_entries.is_empty() && tracked.sent_len == len {
                continue;
            }
            let update = if tracked.needs_reset {
                EntriesUpdate::Reset(
                    entries
                        .iter()
                        .map(|entry| entry_snapshot(entry, thread.read(cx), cx))
                        .collect(),
                )
            } else {
                let changed: BTreeSet<usize> = tracked
                    .dirty_entries
                    .iter()
                    .copied()
                    .chain(tracked.sent_len.min(len)..len)
                    .filter(|index| *index < len)
                    .collect();
                EntriesUpdate::Patch {
                    len,
                    changed: changed
                        .into_iter()
                        .filter_map(|index| {
                            entries
                                .get(index)
                                .map(|entry| (index, entry_snapshot(entry, thread.read(cx), cx)))
                        })
                        .collect(),
                }
            };
            hub.update_entries(id, update);
            tracked.needs_reset = false;
            tracked.dirty_entries.clear();
            tracked.sent_len = len;
        }
    }

    /// Sends in the background with a timeout, so a slow push service never holds up Zed.
    fn send_notification(&self, notification: PushNotification, cx: &mut Context<Self>) {
        let Some(push) = self.push.clone() else {
            return;
        };
        let http_client: Arc<dyn HttpClient> = cx.http_client();
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            for delivery in push.deliveries(&notification) {
                let send = http_client.send(delivery.request.map(AsyncBody::from));
                let timeout = std::pin::pin!(executor.timer(PUSH_TIMEOUT));
                match futures::future::select(send, timeout).await {
                    Either::Left((Ok(response), _)) => {
                        let status = response.status();
                        // The phone unsubscribed or the subscription expired.
                        if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
                            push.remove_endpoint(&delivery.endpoint).log_err();
                        } else if !status.is_success() {
                            log::warn!("remote control: the push service answered {status}");
                        }
                    }
                    Either::Left((Err(error), _)) => {
                        log::warn!("remote control: failed to send a notification: {error:#}");
                    }
                    Either::Right(_) => {
                        log::warn!("remote control: sending a notification timed out");
                    }
                }
            }
        })
        .detach();
    }

    fn on_thread_event(
        &mut self,
        id: &str,
        thread: &Entity<AcpThread>,
        event: &AcpThreadEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(tracked) = self.tracked.get_mut(id) else {
            return;
        };
        match event {
            AcpThreadEvent::EntryUpdated(index) => {
                tracked.dirty_entries.insert(*index);
            }
            // A permission request changes the status of a tool call somewhere in the list,
            // and removals shift indices: both are rare, so rebuild everything.
            AcpThreadEvent::EntriesRemoved(_)
            | AcpThreadEvent::ToolAuthorizationRequested(_)
            | AcpThreadEvent::ToolAuthorizationReceived(_)
            | AcpThreadEvent::ElicitationRequested(_)
            | AcpThreadEvent::ElicitationResponded(_) => {
                tracked.needs_reset = true;
            }
            AcpThreadEvent::Error
            | AcpThreadEvent::LoadError(_)
            | AcpThreadEvent::ConnectionLost => {
                tracked.errored = true;
            }
            AcpThreadEvent::StatusChanged => {
                if thread.read(cx).status() == ThreadStatus::Generating {
                    tracked.errored = false;
                }
            }
            _ => {}
        }
    }

    fn apply_action(&mut self, action: RemoteAction, cx: &mut Context<Self>) -> ActionReply {
        let conversation_id = match &action {
            RemoteAction::SendMessage {
                conversation_id, ..
            }
            | RemoteAction::ResolvePermission {
                conversation_id, ..
            }
            | RemoteAction::Stop { conversation_id }
            | RemoteAction::AnswerInput {
                conversation_id, ..
            } => conversation_id.clone(),
        };
        let tracked = self
            .tracked
            .get(&conversation_id)
            .ok_or(ActionError::NotFound)?;
        let thread_view = tracked.thread_view.upgrade().ok_or(ActionError::NotFound)?;
        let window = tracked.window;
        match action {
            RemoteAction::SendMessage { text, .. } => window
                .update(cx, |_, window, cx| {
                    thread_view.update(cx, |view, cx| view.remote_send_message(text, window, cx))
                })
                .map_err(|_| ActionError::NotFound)?
                .map_err(ActionError::Conflict),
            RemoteAction::ResolvePermission {
                permission_request_id,
                allow,
                ..
            } => {
                let request_id: PermissionRequestId =
                    serde_json::from_value(serde_json::Value::String(permission_request_id))
                        .map_err(|_| ActionError::Conflict("Richiesta non valida.".to_string()))?;
                window
                    .update(cx, |_, window, cx| {
                        thread_view.update(cx, |view, cx| {
                            view.remote_resolve_permission(request_id, allow, window, cx)
                        })
                    })
                    .map_err(|_| ActionError::NotFound)?
                    .map_err(ActionError::Conflict)
            }
            RemoteAction::Stop { .. } => {
                thread_view.update(cx, |view, cx| view.cancel_generation(cx));
                Ok(())
            }
            RemoteAction::AnswerInput {
                input_id, answer, ..
            } => thread_view
                .update(cx, |view, cx| {
                    view.remote_answer_input(&input_id, answer, cx)
                })
                .map_err(ActionError::Conflict),
        }
    }
}

fn collect_conversations(cx: &App) -> Vec<FoundConversation> {
    let Some(app_state) = workspace::AppState::try_global(cx) else {
        return Vec::new();
    };
    let store = app_state.workspace_store.read(cx);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (window, workspace) in store.workspaces_with_windows() {
        let Some(workspace) = workspace.upgrade() else {
            continue;
        };
        let workspace = workspace.read(cx);
        let Some(panel) = workspace.panel::<AgentPanel>(cx) else {
            continue;
        };
        let project = project_name(workspace, cx);
        for conversation_view in panel.read(cx).conversation_views() {
            let Some(thread_view) = conversation_view.read(cx).root_thread_view() else {
                continue;
            };
            let thread = thread_view.read(cx).thread.clone();
            // The panel keeps an empty new chat in memory but hides it until its first message.
            if thread.read(cx).entries().is_empty() {
                continue;
            }
            let id = thread.read(cx).session_id().0.to_string();
            if seen.insert(id.clone()) {
                found.push(FoundConversation {
                    id,
                    window,
                    thread_view,
                    thread,
                    project: project.clone(),
                });
            }
        }
    }
    found
}

fn zed_is_focused(cx: &mut App) -> bool {
    cx.windows().into_iter().any(|window| {
        window
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false)
    })
}

fn project_name(workspace: &Workspace, cx: &App) -> String {
    let names: Vec<String> = workspace
        .root_paths(cx)
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    if names.is_empty() {
        "Senza progetto".to_string()
    } else {
        names.join(", ")
    }
}

fn conversation_summary(
    conversation: &FoundConversation,
    errored: bool,
    cx: &App,
) -> ConversationSummary {
    let thread = conversation.thread.read(cx);
    let title = thread
        .title()
        .map(|title| truncate(title.trim(), MAX_TITLE_CHARS))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Nuova conversazione".to_string());
    let permission = conversation
        .thread_view
        .read(cx)
        .remote_pending_permission(cx)
        .map(
            |(request_id, tool_call_id, allow_blocked)| PermissionPrompt {
                request_id: permission_request_id_string(request_id),
                title: tool_call_id
                    .and_then(|tool_call_id| {
                        thread.entries().iter().find_map(|entry| match entry {
                            AgentThreadEntry::ToolCall(call) if call.id == tool_call_id => {
                                Some(truncate(call.label.read(cx).source(), MAX_TITLE_CHARS))
                            }
                            _ => None,
                        })
                    })
                    .unwrap_or_else(|| "richiesta dell'agente".to_string()),
                allow_blocked,
            },
        );
    let input = conversation.thread_view.read(cx).remote_pending_input(cx);
    let status = if permission.is_some() {
        ConversationStatus::WaitingForPermission
    } else if input.is_some() {
        ConversationStatus::WaitingForInput
    } else if thread.status() == ThreadStatus::Generating {
        ConversationStatus::Working
    } else if errored {
        ConversationStatus::Error
    } else {
        ConversationStatus::Idle
    };
    ConversationSummary {
        id: conversation.id.clone(),
        title,
        project: conversation.project.clone(),
        status,
        permission,
        input,
    }
}

fn permission_request_id_string(request_id: PermissionRequestId) -> String {
    match serde_json::to_value(request_id) {
        Ok(serde_json::Value::String(id)) => id,
        Ok(other) => other.to_string(),
        Err(error) => {
            log::error!("remote control: failed to encode a permission request id: {error}");
            String::new()
        }
    }
}

fn entry_snapshot(entry: &AgentThreadEntry, thread: &AcpThread, cx: &App) -> EntrySnapshot {
    match entry {
        AgentThreadEntry::UserMessage(message) => EntrySnapshot {
            kind: EntryKind::User,
            text: truncate(&message.content.to_markdown(cx), MAX_ENTRY_TEXT_CHARS),
            thought: false,
            tool: None,
        },
        AgentThreadEntry::AssistantMessage(message) => {
            let mut has_thought = false;
            let text = message
                .chunks
                .iter()
                .filter_map(|chunk| match chunk {
                    AssistantMessageChunk::Message { block, .. } => Some(block.to_markdown(cx)),
                    AssistantMessageChunk::Thought { .. } => {
                        has_thought = true;
                        None
                    }
                })
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            EntrySnapshot {
                kind: EntryKind::Assistant,
                thought: has_thought && text.is_empty(),
                text: truncate(&text, MAX_ENTRY_TEXT_CHARS),
                tool: None,
            }
        }
        AgentThreadEntry::ToolCall(call) => EntrySnapshot {
            kind: EntryKind::Tool,
            text: truncate(call.label.read(cx).source(), MAX_TITLE_CHARS),
            thought: false,
            tool: Some(ToolSnapshot {
                status: tool_status(call.status()),
                group: (!call.is_subagent()).then(|| tool_group(GroupedKind::of(call))),
            }),
        },
        AgentThreadEntry::SessionMessage(message) => EntrySnapshot {
            kind: EntryKind::Other,
            text: truncate(&message.content.to_markdown(cx), MAX_ENTRY_TEXT_CHARS),
            thought: false,
            tool: None,
        },
        AgentThreadEntry::Elicitation(id) => {
            let text = match thread.elicitation(id) {
                Some((_, elicitation)) => {
                    let outcome = match elicitation.status {
                        ElicitationStatus::Pending { .. } => "in attesa di risposta",
                        ElicitationStatus::Accepted | ElicitationStatus::Completed => {
                            "risposta inviata"
                        }
                        ElicitationStatus::Declined => "rifiutata",
                        ElicitationStatus::Canceled => "annullata",
                    };
                    format!(
                        "Domanda dell'agente ({outcome}): {}",
                        elicitation.request.message
                    )
                }
                None => "Domanda dell'agente.".to_string(),
            };
            EntrySnapshot {
                kind: EntryKind::Other,
                text: truncate(&text, MAX_ENTRY_TEXT_CHARS),
                thought: false,
                tool: None,
            }
        }
        AgentThreadEntry::ContextCompaction(_) => EntrySnapshot {
            kind: EntryKind::Other,
            text: "Contesto compattato.".to_string(),
            thought: false,
            tool: None,
        },
    }
}

fn tool_status(status: ToolCallStatus) -> ToolStatus {
    match status {
        ToolCallStatus::Pending | ToolCallStatus::Paused => ToolStatus::Pending,
        ToolCallStatus::WaitingForConfirmation => ToolStatus::WaitingForPermission,
        ToolCallStatus::InProgress => ToolStatus::Running,
        ToolCallStatus::Completed => ToolStatus::Completed,
        ToolCallStatus::Failed => ToolStatus::Failed,
        ToolCallStatus::Rejected => ToolStatus::Rejected,
        ToolCallStatus::Canceled => ToolStatus::Canceled,
    }
}

fn tool_group(kind: GroupedKind) -> ToolGroup {
    match kind {
        GroupedKind::Command => ToolGroup::Command,
        GroupedKind::Read => ToolGroup::Read,
        GroupedKind::Search => ToolGroup::Search,
        GroupedKind::Edit => ToolGroup::Edit,
        GroupedKind::Other => ToolGroup::Other,
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((byte_index, _)) => format!("{}…", &text[..byte_index]),
        None => text.to_string(),
    }
}
