//! Ask (Matthew): chat with the AI provider picked in Settings, with streamed replies.
//!
//! - Providers: OpenRouter, OpenAI ("ChatGPT"), Anthropic ("Claude"), or any
//!   OpenAI-compatible server ("Custom"). Each keeps its own model, effort and key.
//! - API keys live in Windows Credential Manager (generic credentials
//!   "iNotch/<provider>"); a key is read only when a message is sent.
//! - The chat stays in memory until iNotch quits or "New chat". With "Permanent
//!   chat" on, it is also saved to `chat.dat`, encrypted with DPAPI.
//! - Requests go only to the picked provider (streamed, server-sent events).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, Timer, VecModel};
use windows::core::{HSTRING, PWSTR};
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};

use crate::config::{self, Settings};
use crate::net;
use crate::notch;
use crate::platform;
use crate::{AppWindow, Ask as AskGlobal, ChatItem, SettingsWindow};

const CHAT_FILE: &str = "chat.dat";
/// Earlier messages sent along with a new one.
const CONTEXT_MESSAGES: usize = 30;
/// Streamed text reaches the UI at most this often.
const FLUSH_EVERY: Duration = Duration::from_millis(60);
/// Typing in the model or base URL field is saved once typing pauses.
const SAVE_AFTER: Duration = Duration::from_millis(600);
const SYSTEM_PROMPT: &str = "You are Matthew, a friendly assistant that lives in the notch of the user's \
Windows PC (the iNotch app). Answers appear in a small chat panel, so keep them short and clear. Use plain \
text: no tables or headings, and only light Markdown when it really helps.";

const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Claude models that can fall back to another Claude model when overloaded.
const FALLBACK_MODELS: [&str; 5] = [
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
];
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    OpenRouter,
    OpenAI,
    Anthropic,
    Custom,
}

/// In the order of the Settings segmented control.
const PROVIDERS: [Provider; 4] = [
    Provider::OpenRouter,
    Provider::OpenAI,
    Provider::Anthropic,
    Provider::Custom,
];

impl Provider {
    fn index(self) -> i32 {
        PROVIDERS.iter().position(|p| *p == self).unwrap_or(0) as i32
    }

    fn from_index(i: i32) -> Provider {
        usize::try_from(i)
            .ok()
            .and_then(|i| PROVIDERS.get(i))
            .copied()
            .unwrap_or_default()
    }

    /// Name shown in the notch and Settings.
    fn label(self) -> &'static str {
        match self {
            Provider::OpenRouter => "OpenRouter",
            Provider::OpenAI => "ChatGPT",
            Provider::Anthropic => "Claude",
            Provider::Custom => "Custom",
        }
    }

    /// Name used in error messages.
    fn company(self) -> &'static str {
        match self {
            Provider::OpenRouter => "OpenRouter",
            Provider::OpenAI => "OpenAI",
            Provider::Anthropic => "Anthropic",
            Provider::Custom => "Your server",
        }
    }

    fn credential(self) -> &'static str {
        match self {
            Provider::OpenRouter => "iNotch/OpenRouter",
            Provider::OpenAI => "iNotch/OpenAI",
            Provider::Anthropic => "iNotch/Anthropic",
            Provider::Custom => "iNotch/Custom",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    #[default]
    Medium,
    High,
    XHigh,
}

const EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::XHigh];

impl Effort {
    fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct ProviderSettings {
    pub model: String,
    pub effort: Effort,
    /// Custom provider only: the server's OpenAI-compatible base URL.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base_url: String,
}

impl ProviderSettings {
    fn with_model(model: &str) -> ProviderSettings {
        ProviderSettings {
            model: model.into(),
            ..Default::default()
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct AskSettings {
    pub provider: Provider,
    pub openrouter: ProviderSettings,
    pub openai: ProviderSettings,
    pub anthropic: ProviderSettings,
    pub custom: ProviderSettings,
}

impl Default for AskSettings {
    fn default() -> Self {
        AskSettings {
            provider: Provider::OpenRouter,
            // OpenRouter's router: picks a model for each message.
            openrouter: ProviderSettings::with_model("openrouter/auto"),
            openai: ProviderSettings::default(),
            anthropic: ProviderSettings::with_model("claude-opus-5-5"),
            custom: ProviderSettings::default(),
        }
    }
}

impl AskSettings {
    fn current(&self) -> &ProviderSettings {
        match self.provider {
            Provider::OpenRouter => &self.openrouter,
            Provider::OpenAI => &self.openai,
            Provider::Anthropic => &self.anthropic,
            Provider::Custom => &self.custom,
        }
    }

    fn current_mut(&mut self) -> &mut ProviderSettings {
        match self.provider {
            Provider::OpenRouter => &mut self.openrouter,
            Provider::OpenAI => &mut self.openai,
            Provider::Anthropic => &mut self.anthropic,
            Provider::Custom => &mut self.custom,
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Message {
    role: String,
    content: String,
    #[serde(default)]
    failed: bool,
    /// Unix seconds; 0 for chats saved before times were kept.
    #[serde(default)]
    time: i64,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct SavedChat {
    messages: Vec<Message>,
}

thread_local! {
    static ASK: RefCell<Weak<Ask>> = const { RefCell::new(Weak::new()) };
}

fn with_ask(f: impl FnOnce(&Rc<Ask>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        ASK.with(|a| {
            if let Some(ask) = a.borrow().upgrade() {
                f(&ask);
            }
        })
    });
}

pub struct Ask {
    ui: slint::Weak<AppWindow>,
    settings_ui: slint::Weak<SettingsWindow>,
    settings: Rc<RefCell<Settings>>,
    messages: RefCell<Vec<Message>>,
    items: Rc<VecModel<ChatItem>>,
    /// Cancel flag of the reply being streamed.
    stream: RefCell<Option<Arc<AtomicBool>>>,
    /// Identifies the current reply; results of older ones are ignored.
    seq: Cell<u32>,
    /// The current provider has a key saved.
    has_key: Cell<bool>,
    save_timer: Timer,
}

impl Ask {
    pub fn start(app: &AppWindow, settings_window: &SettingsWindow, settings: Rc<RefCell<Settings>>) -> Rc<Ask> {
        let saved: Option<SavedChat> = settings.borrow().permanent_chat.then(load_chat).flatten();
        let provider = settings.borrow().ask.provider;
        let ask = Rc::new(Ask {
            ui: app.as_weak(),
            settings_ui: settings_window.as_weak(),
            settings,
            messages: RefCell::new(saved.map(|c| c.messages).unwrap_or_default()),
            items: Rc::new(VecModel::default()),
            stream: RefCell::new(None),
            seq: Cell::new(0),
            has_key: Cell::new(read_key(provider).is_some()),
            save_timer: Timer::default(),
        });
        ASK.with(|a| *a.borrow_mut() = Rc::downgrade(&ask));

        let g = app.global::<AskGlobal>();
        g.set_messages(ModelRc::from(ask.items.clone()));
        let weak = Rc::downgrade(&ask);
        let on = move |f: fn(&Rc<Ask>)| {
            let weak = weak.clone();
            move || {
                if let Some(a) = weak.upgrade() {
                    f(&a);
                }
            }
        };
        let with_text = |f: fn(&Ask, &str)| {
            let w = Rc::downgrade(&ask);
            move |text: slint::SharedString| {
                if let Some(a) = w.upgrade() {
                    f(&a, text.as_str());
                }
            }
        };
        let with_index = |f: fn(&Ask, i32)| {
            let w = Rc::downgrade(&ask);
            move |i: i32| {
                if let Some(a) = w.upgrade() {
                    f(&a, i);
                }
            }
        };
        g.on_send(with_text(Ask::send));
        g.on_stop(on(|a| a.stop()));
        g.on_new_chat(on(|a| a.new_chat()));
        let w = Rc::downgrade(&ask);
        g.on_copy(move |i| {
            if let Some(a) = w.upgrade() {
                if let Some(m) = a.messages.borrow().get(i as usize) {
                    platform::write_clipboard_text(&m.content);
                }
            }
        });

        let s = settings_window;
        s.set_permanent_chat(ask.settings.borrow().permanent_chat);
        s.on_ask_provider_changed(with_index(Ask::set_provider));
        s.on_ask_model_changed(with_text(Ask::set_model));
        s.on_ask_base_url_changed(with_text(Ask::set_base_url));
        s.on_ask_effort_changed(with_index(Ask::set_effort));
        s.on_ask_save_key(with_text(Ask::save_key));
        s.on_ask_remove_key(on(|a| a.remove_key()));
        let w = Rc::downgrade(&ask);
        s.on_permanent_chat_changed(move |on| {
            if let Some(a) = w.upgrade() {
                a.set_permanent(on);
            }
        });

        ask.show_chat();
        ask.show_settings();
        ask
    }

    // --- Chat --------------------------------------------------------------

    fn item(m: &Message, pending: bool) -> ChatItem {
        let time = if m.time > 0 {
            crate::system::short_date(m.time)
        } else {
            String::new()
        };
        ChatItem {
            mine: m.role == "user",
            text: m.content.as_str().into(),
            pending,
            failed: m.failed,
            time: time.into(),
        }
    }

    fn show_chat(&self) {
        let streaming = self.stream.borrow().is_some();
        let messages = self.messages.borrow();
        let last = messages.len().saturating_sub(1);
        let items: Vec<ChatItem> = messages
            .iter()
            .enumerate()
            .map(|(i, m)| {
                Self::item(
                    m,
                    streaming && i == last && m.role == "assistant" && m.content.is_empty(),
                )
            })
            .collect();
        self.items.set_vec(items);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AskGlobal>().set_streaming(streaming);
        }
    }

    fn send(&self, text: &str) {
        let text = text.trim();
        if text.is_empty() || self.stream.borrow().is_some() {
            return;
        }
        let (provider, config) = {
            let s = self.settings.borrow();
            (s.ask.provider, s.ask.current().clone())
        };
        let key = read_key(provider);
        self.has_key.set(key.is_some());
        if !self.ready() {
            self.show_settings();
            return;
        }
        {
            let mut messages = self.messages.borrow_mut();
            // A failed reply isn't worth sending back as context.
            messages.retain(|m| !m.failed);
            messages.push(Message {
                role: "user".into(),
                content: text.into(),
                failed: false,
                time: crate::system::unix_now(),
            });
        }
        let requests = {
            let messages = self.messages.borrow();
            build_request(provider, &config, key.as_deref(), &messages, true).map(|with_effort| {
                (
                    with_effort,
                    build_request(provider, &config, key.as_deref(), &messages, false).ok(),
                )
            })
        };
        let (request, plain) = match requests {
            Ok(r) => r,
            Err(e) => {
                self.messages.borrow_mut().push(Message {
                    role: "assistant".into(),
                    content: e,
                    failed: true,
                    time: crate::system::unix_now(),
                });
                self.show_chat();
                self.save_chat();
                return;
            }
        };
        self.messages.borrow_mut().push(Message {
            role: "assistant".into(),
            content: String::new(),
            failed: false,
            time: crate::system::unix_now(),
        });

        let cancel = Arc::new(AtomicBool::new(false));
        *self.stream.borrow_mut() = Some(cancel.clone());
        let seq = self.seq.get().wrapping_add(1);
        self.seq.set(seq);
        self.show_chat();

        std::thread::spawn(move || {
            let on_text = |text: String| with_ask(move |a| a.append(seq, &text));
            let mut result = stream_reply(&request, provider, &config.model, &cancel, on_text);
            // Some models don't take an effort setting: ask again without it.
            if let (Err(f), Some(plain)) = (&result, &plain) {
                if f.status == 400 && !f.got_text {
                    result = stream_reply(plain, provider, &config.model, &cancel, on_text);
                }
            }
            let result = result.map_err(|f| f.message);
            with_ask(move |a| a.finish(seq, result));
        });
    }

    fn append(&self, seq: u32, text: &str) {
        if seq != self.seq.get() || self.stream.borrow().is_none() {
            return;
        }
        let item = {
            let mut messages = self.messages.borrow_mut();
            let Some(last) = messages.last_mut() else { return };
            last.content.push_str(text);
            Self::item(last, false)
        };
        let row = self.items.row_count().saturating_sub(1);
        self.items.set_row_data(row, item);
    }

    fn finish(&self, seq: u32, result: Result<(), String>) {
        if seq != self.seq.get() {
            return;
        }
        *self.stream.borrow_mut() = None;
        {
            let mut messages = self.messages.borrow_mut();
            if let Some(last) = messages.last_mut() {
                match result {
                    Err(e) => {
                        if last.content.is_empty() {
                            last.content = e;
                            last.failed = true;
                        } else {
                            last.content.push_str(&format!("\n\n({e})"));
                        }
                    }
                    Ok(()) if last.content.trim().is_empty() => {
                        last.content = "No reply came back. Try again, or pick another model in Settings.".into();
                        last.failed = true;
                    }
                    Ok(()) => last.content = tidy(&last.content),
                }
            }
        }
        self.show_chat();
        self.save_chat();
    }

    /// Stops the reply being streamed, keeping what arrived so far.
    fn stop(&self) {
        let Some(cancel) = self.stream.borrow_mut().take() else {
            return;
        };
        cancel.store(true, Ordering::Relaxed);
        // Ignore anything the worker still sends.
        self.seq.set(self.seq.get().wrapping_add(1));
        {
            let mut messages = self.messages.borrow_mut();
            if messages
                .last()
                .is_some_and(|m| m.role == "assistant" && m.content.trim().is_empty())
            {
                messages.pop();
            } else if let Some(last) = messages.last_mut() {
                last.content = tidy(&last.content);
            }
        }
        self.show_chat();
        self.save_chat();
    }

    fn new_chat(&self) {
        self.stop();
        self.messages.borrow_mut().clear();
        self.show_chat();
        self.save_chat();
    }

    fn save_chat(&self) {
        let path = config::data_dir().join(CHAT_FILE);
        let messages = self.messages.borrow();
        if !self.settings.borrow().permanent_chat || messages.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let chat = SavedChat {
            messages: messages.clone(),
        };
        if let Some(bytes) = serde_json::to_vec(&chat)
            .ok()
            .and_then(|j| config::protect(&j, "iNotch chat"))
        {
            config::write_file(CHAT_FILE, &bytes);
        }
    }

    fn set_permanent(&self, on: bool) {
        {
            let mut s = self.settings.borrow_mut();
            s.permanent_chat = on;
            s.save();
        }
        self.save_chat();
    }

    // --- Provider, model and key ---------------------------------------------

    /// Can send: a key is saved, or a custom server (which may not need one) is set.
    fn ready(&self) -> bool {
        let s = self.settings.borrow();
        self.has_key.get() || (s.ask.provider == Provider::Custom && !s.ask.custom.base_url.trim().is_empty())
    }

    /// Shows the current provider's settings in the notch and the Settings window.
    fn show_settings(&self) {
        let (provider, config) = {
            let s = self.settings.borrow();
            (s.ask.provider, s.ask.current().clone())
        };
        let ready = self.ready();
        if let Some(ui) = self.ui.upgrade() {
            let g = ui.global::<AskGlobal>();
            g.set_has_key(ready);
            g.set_provider(provider.label().into());
            g.set_model(config.model.trim().into());
        }
        if let Some(s) = self.settings_ui.upgrade() {
            s.set_ask_has_key(self.has_key.get());
            s.set_ask_provider(provider.index());
            s.set_ask_effort(EFFORTS.iter().position(|e| *e == config.effort).unwrap_or(1) as i32);
            // Leave the fields alone while they're being typed in.
            if s.get_ask_model() != config.model.as_str() {
                s.set_ask_model(config.model.as_str().into());
            }
            if s.get_ask_base_url() != config.base_url.as_str() {
                s.set_ask_base_url(config.base_url.as_str().into());
            }
        }
    }

    fn change(&self, f: impl FnOnce(&mut AskSettings)) {
        f(&mut self.settings.borrow_mut().ask);
        let settings = self.settings.clone();
        self.save_timer
            .start(slint::TimerMode::SingleShot, SAVE_AFTER, move || {
                settings.borrow().save()
            });
    }

    fn set_provider(&self, index: i32) {
        let provider = Provider::from_index(index);
        self.change(|a| a.provider = provider);
        self.has_key.set(read_key(provider).is_some());
        self.show_settings();
    }

    fn set_model(&self, model: &str) {
        let model = model.to_string();
        self.change(|a| a.current_mut().model = model);
        self.show_settings();
    }

    fn set_base_url(&self, url: &str) {
        let url = url.to_string();
        self.change(|a| a.current_mut().base_url = url);
        self.show_settings();
    }

    fn set_effort(&self, index: i32) {
        let effort = usize::try_from(index)
            .ok()
            .and_then(|i| EFFORTS.get(i))
            .copied()
            .unwrap_or_default();
        self.change(|a| a.current_mut().effort = effort);
        self.show_settings();
    }

    fn save_key(&self, key: &str) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        let provider = self.settings.borrow().ask.provider;
        self.has_key
            .set(write_key(provider, key) || read_key(provider).is_some());
        self.show_settings();
    }

    fn remove_key(&self) {
        let provider = self.settings.borrow().ask.provider;
        unsafe {
            let _ = CredDeleteW(&HSTRING::from(provider.credential()), CRED_TYPE_GENERIC, None);
        }
        self.has_key.set(false);
        self.show_settings();
    }

    pub fn on_event(&self, event: notch::Event) {
        // The key may have been changed in Credential Manager meanwhile.
        if let notch::Event::Shown(notch::PANEL_ASK) = event {
            let has = read_key(self.settings.borrow().ask.provider).is_some();
            if has != self.has_key.get() {
                self.has_key.set(has);
                self.show_settings();
            }
        }
    }
}

/// Markdown that reads badly as plain text: bold markers and heading hashes.
fn tidy(text: &str) -> String {
    text.trim()
        .lines()
        .map(|l| l.trim_start_matches('#').trim_start_matches(' ').replace("**", ""))
        .collect::<Vec<_>>()
        .join("\n")
}

// --- Requests ---------------------------------------------------------------------

struct Request {
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

/// The chat request for `provider`, with the latest messages as context.
fn build_request(
    provider: Provider,
    config: &ProviderSettings,
    key: Option<&str>,
    messages: &[Message],
    with_effort: bool,
) -> Result<Request, String> {
    let model = config.model.trim();
    if model.is_empty() {
        return Err("No model set. Add one in Settings.".into());
    }
    let effort = config.effort.as_str();
    let start = messages.len().saturating_sub(CONTEXT_MESSAGES);
    let context: Vec<Value> = messages[start..]
        .iter()
        .filter(|m| !m.failed)
        // The conversation has to start with the user.
        .skip_while(|m| m.role != "user")
        .map(|m| json!({ "role": m.role, "content": m.content }))
        .collect();
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];

    if provider == Provider::Anthropic {
        headers.push(("x-api-key".into(), key.unwrap_or_default().into()));
        headers.push(("anthropic-version".into(), ANTHROPIC_VERSION.into()));
        let mut body = json!({
            "model": model,
            "max_tokens": 64000,
            "stream": true,
            "system": SYSTEM_PROMPT,
            "messages": context,
        });
        if with_effort {
            body["output_config"] = json!({ "effort": effort });
        }
        if FALLBACK_MODELS.contains(&model) {
            headers.push(("anthropic-beta".into(), FALLBACK_BETA.into()));
            body["fallbacks"] = json!("default");
        }
        return Ok(Request {
            url: "https://api.anthropic.com/v1/messages".into(),
            headers,
            body: body.to_string(),
        });
    }

    // OpenAI-compatible chat completions.
    let url = match provider {
        Provider::OpenRouter => "https://openrouter.ai/api/v1/chat/completions".to_string(),
        Provider::OpenAI => "https://api.openai.com/v1/chat/completions".to_string(),
        _ => {
            let base = config.base_url.trim().trim_end_matches('/');
            if base.is_empty() {
                return Err("Add your server's base URL in Settings.".into());
            }
            let local = ["http://localhost", "http://127.0.0.1"].iter().any(|p| {
                base.strip_prefix(p)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
            });
            if !base.starts_with("https://") && !local {
                return Err("The base URL has to start with https:// (or http://localhost).".into());
            }
            format!("{base}/chat/completions")
        }
    };
    if let Some(key) = key {
        headers.push(("Authorization".into(), format!("Bearer {key}")));
    }
    if provider == Provider::OpenRouter {
        headers.push(("X-Title".into(), "iNotch".into()));
    }
    let messages: Vec<Value> = std::iter::once(json!({ "role": "system", "content": SYSTEM_PROMPT }))
        .chain(context)
        .collect();
    let mut body = json!({ "model": model, "stream": true, "messages": messages });
    if with_effort {
        if provider == Provider::OpenRouter {
            body["reasoning"] = json!({ "effort": effort });
        } else {
            body["reasoning_effort"] = json!(effort);
        }
    }
    Ok(Request {
        url,
        headers,
        body: body.to_string(),
    })
}

struct Failure {
    status: u16,
    message: String,
    /// Some of the reply had already arrived.
    got_text: bool,
}

/// Sends the chat and streams the reply's text to `on_text` in small batches.
fn stream_reply(
    request: &Request,
    provider: Provider,
    model: &str,
    cancel: &AtomicBool,
    on_text: impl Fn(String),
) -> Result<(), Failure> {
    let company = provider.company();
    let headers: Vec<(&str, &str)> = request.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut sse = Sse::default();
    let mut raw = Vec::new();
    let mut pending = String::new();
    let mut got_text = false;
    let mut last_flush = Instant::now();
    let mut error: Option<String> = None;

    let status = net::request("POST", &request.url, &headers, Some(request.body.as_bytes()), |chunk| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        if raw.len() < 16 * 1024 {
            raw.extend_from_slice(chunk);
        }
        sse.feed(chunk, |event| match event {
            Event::Text(t) => pending.push_str(&t),
            Event::Error(e) => error = Some(e),
        });
        if !pending.is_empty() && last_flush.elapsed() >= FLUSH_EVERY {
            got_text = true;
            on_text(std::mem::take(&mut pending));
            last_flush = Instant::now();
        }
        true
    })
    .map_err(|_| Failure {
        status: 0,
        message: if provider == Provider::Custom {
            "Can't reach your server. Check the base URL in Settings.".into()
        } else {
            format!("Can't reach {company}. Check your internet connection.")
        },
        got_text: false,
    })?;

    if !pending.is_empty() {
        got_text = true;
        on_text(pending);
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    if status != 200 {
        let detail = serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_string));
        let message = match status {
            401 | 403 => format!("{company} didn't accept the API key. Check it in Settings."),
            402 => format!("Your {company} account is out of credits."),
            404 if provider == Provider::Custom => {
                "Nothing found there. Check the base URL and model in Settings.".to_string()
            }
            404 => format!("{company} doesn't know the model \"{model}\". Check it in Settings."),
            429 => format!("Limit reached at {company}. Wait a moment and try again."),
            _ => detail.unwrap_or_else(|| format!("{company} answered with error {status}.")),
        };
        return Err(Failure {
            status,
            message,
            got_text,
        });
    }
    match error {
        Some(message) => Err(Failure {
            status,
            message,
            got_text,
        }),
        None => Ok(()),
    }
}

enum Event {
    Text(String),
    Error(String),
}

/// Server-sent events: "data: {json}" lines; "event:" and ":" lines are ignored.
/// Lines can arrive split across chunks, even inside a UTF-8 character. Reads
/// both OpenAI-style chunks and Anthropic's Messages stream.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
}

impl Sse {
    fn feed(&mut self, chunk: &[u8], mut on: impl FnMut(Event)) {
        for &b in chunk {
            if b != b'\n' {
                self.line.push(b);
                continue;
            }
            let text = String::from_utf8_lossy(&self.line).trim().to_string();
            self.line.clear();
            let Some(data) = text.strip_prefix("data:").map(str::trim) else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(message) = event["error"]["message"].as_str() {
                on(Event::Error(message.to_string()));
            }
            // OpenAI-compatible.
            if let Some(delta) = event["choices"][0]["delta"]["content"].as_str() {
                if !delta.is_empty() {
                    on(Event::Text(delta.to_string()));
                }
            }
            // Anthropic.
            if event["type"] == "content_block_delta" && event["delta"]["type"] == "text_delta" {
                if let Some(delta) = event["delta"]["text"].as_str() {
                    if !delta.is_empty() {
                        on(Event::Text(delta.to_string()));
                    }
                }
            }
            if event["type"] == "message_delta" && event["delta"]["stop_reason"] == "refusal" {
                on(Event::Error("The model declined to answer that.".into()));
            }
        }
    }
}

// --- Credential Manager --------------------------------------------------------

fn read_key(provider: Provider) -> Option<String> {
    unsafe {
        let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
        CredReadW(
            &HSTRING::from(provider.credential()),
            CRED_TYPE_GENERIC,
            None,
            &mut cred,
        )
        .ok()?;
        let c = &*cred;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let key = String::from_utf8(bytes.to_vec()).ok();
        CredFree(cred as *const _);
        key.filter(|k| !k.is_empty())
    }
}

fn write_key(provider: Provider, key: &str) -> bool {
    let mut target: Vec<u16> = provider.credential().encode_utf16().chain(Some(0)).collect();
    let mut user: Vec<u16> = format!("{} API key", provider.company())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut blob = key.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        UserName: PWSTR(user.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    unsafe { CredWriteW(&cred, 0).is_ok() }
}

fn load_chat() -> Option<SavedChat> {
    let bytes = std::fs::read(config::data_dir().join(CHAT_FILE)).ok()?;
    serde_json::from_slice(&config::unprotect(&bytes)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> (String, Vec<String>) {
        let mut sse = Sse::default();
        let (mut text, mut errors) = (String::new(), Vec::new());
        for chunk in chunks {
            sse.feed(chunk, |e| match e {
                Event::Text(t) => text.push_str(&t),
                Event::Error(e) => errors.push(e),
            });
        }
        (text, errors)
    }

    #[test]
    fn joins_deltas_across_chunks() {
        let stream = ": OPENROUTER PROCESSING\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"lo é\"}}]}\n\ndata: [DONE]\n\n";
        let bytes = stream.as_bytes();
        // Split everywhere, including inside "é".
        for cut in 1..bytes.len() {
            let (text, errors) = run(&[&bytes[..cut], &bytes[cut..]]);
            assert_eq!(text, "Hello é", "cut at {cut}");
            assert!(errors.is_empty());
        }
    }

    #[test]
    fn reports_errors_in_the_stream() {
        let (text, errors) = run(&[b"data: {\"error\":{\"message\":\"Model is overloaded\"}}\n\n"]);
        assert_eq!(text, "");
        assert_eq!(errors, ["Model is overloaded"]);
    }

    #[test]
    fn reads_anthropic_streams() {
        let stream = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" there\"}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n";
        assert_eq!(run(&[stream.as_bytes()]), ("Hi there".to_string(), vec![]));

        let refusal = "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n\n";
        assert_eq!(run(&[refusal.as_bytes()]).1.len(), 1);

        let error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        assert_eq!(run(&[error.as_bytes()]).1, ["Overloaded"]);
    }

    fn chat() -> Vec<Message> {
        let m = |role: &str, content: &str| Message {
            role: role.into(),
            content: content.into(),
            failed: false,
            time: 0,
        };
        vec![m("assistant", "stray"), m("user", "Hi"), m("assistant", "Hello")]
    }

    #[test]
    fn builds_requests_per_provider() {
        let config = |model: &str| ProviderSettings {
            model: model.into(),
            effort: Effort::High,
            base_url: String::new(),
        };

        let r = build_request(
            Provider::OpenRouter,
            &config("openrouter/auto"),
            Some("k"),
            &chat(),
            true,
        )
        .unwrap();
        let body: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(r.url, "https://openrouter.ai/api/v1/chat/completions");
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "Hi");
        assert!(r.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer k"));

        let r = build_request(Provider::OpenAI, &config("gpt-x"), Some("k"), &chat(), false).unwrap();
        let body: Value = serde_json::from_str(&r.body).unwrap();
        assert!(body.get("reasoning_effort").is_none());

        let r = build_request(
            Provider::Anthropic,
            &config("claude-opus-5-5"),
            Some("k"),
            &chat(),
            true,
        )
        .unwrap();
        let body: Value = serde_json::from_str(&r.body).unwrap();
        assert_eq!(r.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["system"], SYSTEM_PROMPT);
        assert_eq!(body["messages"][0]["role"], "user");
        assert!(r.headers.iter().any(|(k, v)| k == "x-api-key" && v == "k"));
        assert!(r.headers.iter().any(|(k, _)| k == "anthropic-beta"));

        let r = build_request(
            Provider::Anthropic,
            &config("claude-haiku-4-5"),
            Some("k"),
            &chat(),
            true,
        )
        .unwrap();
        assert!(!r.headers.iter().any(|(k, _)| k == "anthropic-beta"));

        assert!(build_request(Provider::OpenAI, &config(" "), Some("k"), &chat(), true).is_err());
    }

    #[test]
    fn checks_custom_base_urls() {
        let custom = |url: &str| ProviderSettings {
            model: "m".into(),
            effort: Effort::Low,
            base_url: url.into(),
        };
        let url = |u: &str| build_request(Provider::Custom, &custom(u), None, &chat(), true).map(|r| r.url);
        assert_eq!(
            url("https://api.x.ai/v1/").unwrap(),
            "https://api.x.ai/v1/chat/completions"
        );
        assert_eq!(
            url("http://localhost:11434/v1").unwrap(),
            "http://localhost:11434/v1/chat/completions"
        );
        assert!(url("http://example.com/v1").is_err());
        assert!(url("http://localhost.example.com/v1").is_err());
        assert!(url("").is_err());
        let r = build_request(Provider::Custom, &custom("https://a/v1"), None, &chat(), true).unwrap();
        assert!(!r.headers.iter().any(|(k, _)| k == "Authorization"));
    }

    #[test]
    fn reads_old_and_partial_settings() {
        let s: AskSettings = serde_json::from_str(r#"{"provider":"anthropic","openai":{"model":"gpt-x"}}"#).unwrap();
        assert_eq!(s.provider, Provider::Anthropic);
        assert_eq!(s.current().model, "claude-opus-5-5");
        assert_eq!(s.openai.effort, Effort::Medium);
        assert_eq!(s.openrouter.model, "openrouter/auto");
    }

    #[test]
    fn tidies_markdown() {
        assert_eq!(tidy("## Title\n**bold** text\n"), "Title\nbold text");
    }
}
