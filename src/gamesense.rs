//! GameSense-compatible loopback HTTP listener that renders game events on the OLED.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tiny_http::{Header, Request, Response, Server};

use crate::device::ArctisNovaPro;

const MAX_BODY: usize = 262_144;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LINES: usize = 8;
const MAX_COLS: usize = 21;
const MAX_GAMES: usize = 64;
const MAX_BINDINGS: usize = 256;
const MAX_KEY_CHARS: usize = 128;

fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= MAX_KEY_CHARS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OledAction {
    RenderText(String),
    ReturnToUi,
}

pub struct GameSenseEngine {
    /// game id -> display name
    games: HashMap<String, String>,
    /// (game, event) -> screened handler `datas` lines; `None` uses the default layout.
    bindings: HashMap<(String, String), Option<Vec<String>>>,
    last_event: Option<Instant>,
    rendered: bool,
}

impl GameSenseEngine {
    pub fn new() -> Self {
        Self {
            games: HashMap::new(),
            bindings: HashMap::new(),
            last_event: None,
            rendered: false,
        }
    }

    pub fn handle_request(
        &mut self,
        method: &str,
        path: &str,
        body: &str,
    ) -> (u16, String, Option<OledAction>) {
        if !method.eq_ignore_ascii_case("POST") {
            return error(404, "not found");
        }
        let path = path.split('?').next().unwrap_or(path);
        if !matches!(
            path,
            "/game_metadata"
                | "/bind_game_event"
                | "/game_event"
                | "/game_heartbeat"
                | "/remove_game"
                | "/stop_game"
        ) {
            return error(404, "not found");
        }
        let value: Value = match serde_json::from_str::<Value>(body) {
            Ok(value) if value.is_object() => value,
            Ok(_) => return error(400, "JSON object required"),
            Err(_) => return error(400, "invalid JSON body"),
        };

        match path {
            "/game_metadata" => self.game_metadata(&value),
            "/bind_game_event" => self.bind_game_event(&value),
            "/game_event" => self.game_event(&value),
            "/game_heartbeat" => self.game_heartbeat(&value),
            "/remove_game" | "/stop_game" => self.stop_game(&value),
            _ => unreachable!(),
        }
    }

    fn game_metadata(&mut self, value: &Value) -> (u16, String, Option<OledAction>) {
        let Some(game) = str_field(value, "game") else {
            return error(400, "game required");
        };
        if !valid_key(game) {
            return error(400, "game name is too long");
        }
        if !self.games.contains_key(game) && self.games.len() >= MAX_GAMES {
            return error(400, "too many registered games");
        }
        let display = str_field(value, "game_display_name").unwrap_or(game);
        self.games.insert(game.to_string(), display.to_string());
        ok()
    }

    fn bind_game_event(&mut self, value: &Value) -> (u16, String, Option<OledAction>) {
        let (Some(game), Some(event)) = (str_field(value, "game"), str_field(value, "event"))
        else {
            return error(400, "game and event required");
        };
        if !valid_key(game) || !valid_key(event) {
            return error(400, "game or event name is too long");
        }
        let key = (game.to_string(), event.to_string());
        if !self.bindings.contains_key(&key) && self.bindings.len() >= MAX_BINDINGS {
            return error(400, "too many bound events");
        }
        let lines = value
            .get("handlers")
            .and_then(Value::as_array)
            .and_then(|handlers| handlers.iter().find_map(screened_datas))
            .map(|lines| lines.into_iter().take(MAX_LINES).collect());
        self.bindings.insert(key, lines);
        ok()
    }

    fn game_event(&mut self, value: &Value) -> (u16, String, Option<OledAction>) {
        let (Some(game), Some(event)) = (str_field(value, "game"), str_field(value, "event"))
        else {
            return error(400, "game and event required");
        };
        let Some(binding) = self.bindings.get(&(game.to_string(), event.to_string())) else {
            return error(404, "unknown event");
        };
        let event_value = value
            .get("data")
            .map(event_value)
            .unwrap_or_default();
        let raw = match binding {
            Some(lines) => lines
                .iter()
                .map(|line| line.replace("{value}", &event_value))
                .collect::<Vec<_>>()
                .join("\n"),
            None => {
                let display = self.games.get(game).map(String::as_str).unwrap_or(game);
                format!("{display}\n{event}: {event_value}")
            }
        };
        let text = clamp_text(&raw.to_ascii_uppercase());
        self.rendered = true;
        self.last_event = Some(Instant::now());
        (
            200,
            json!({"ok": true}).to_string(),
            Some(OledAction::RenderText(text)),
        )
    }

    fn game_heartbeat(&mut self, value: &Value) -> (u16, String, Option<OledAction>) {
        let Some(game) = str_field(value, "game") else {
            return error(400, "game required");
        };
        if !self.games.contains_key(game) {
            return error(404, "unknown game");
        }
        if self.rendered && self.last_event.is_some() {
            self.last_event = Some(Instant::now());
        }
        ok()
    }

    fn stop_game(&mut self, value: &Value) -> (u16, String, Option<OledAction>) {
        let Some(game) = str_field(value, "game") else {
            return error(400, "game required");
        };
        let had_game = self.games.remove(game).is_some();
        let before = self.bindings.len();
        self.bindings.retain(|(g, _), _| g != game);
        if !had_game && before == self.bindings.len() {
            return error(404, "unknown game");
        }
        self.rendered = false;
        self.last_event = None;
        (
            200,
            json!({"ok": true}).to_string(),
            Some(OledAction::ReturnToUi),
        )
    }

    /// Returns `ReturnToUi` once after 30s without events following a render.
    pub fn idle_action(&mut self, now: Instant) -> Option<OledAction> {
        if !self.rendered {
            return None;
        }
        let last = self.last_event?;
        if now.saturating_duration_since(last) < IDLE_TIMEOUT {
            return None;
        }
        self.rendered = false;
        self.last_event = None;
        Some(OledAction::ReturnToUi)
    }
}

impl Default for GameSenseEngine {
    fn default() -> Self {
        Self::new()
    }
}

fn screened_datas(handler: &Value) -> Option<Vec<String>> {
    let device = handler.get("device-type").and_then(Value::as_str)?;
    let mode = handler.get("mode").and_then(Value::as_str)?;
    if !device.to_ascii_lowercase().starts_with("screened")
        || !mode.eq_ignore_ascii_case("screen")
    {
        return None;
    }
    let datas = handler.get("datas")?.as_array()?;
    let lines = datas
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    if lines.is_empty() {
        None
    } else {
        Some(lines)
    }
}

fn event_value(data: &Value) -> String {
    match data.get("value").or_else(|| data.get("frame")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn clamp_text(raw: &str) -> String {
    raw.lines()
        .take(MAX_LINES)
        .map(|line| {
            let line = line.trim_end_matches('\r');
            line.chars().take(MAX_COLS).collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn ok() -> (u16, String, Option<OledAction>) {
    (200, json!({"ok": true}).to_string(), None)
}

fn error(status: u16, message: &str) -> (u16, String, Option<OledAction>) {
    (status, json!({"error": message}).to_string(), None)
}

pub fn apply_oled(device: &ArctisNovaPro, action: OledAction) -> Result<(), String> {
    match action {
        OledAction::RenderText(text) => device.display_text(&text, 0, 0, 1, false),
        OledAction::ReturnToUi => device.return_to_ui(),
    }
}

struct OledWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct WorkerShared {
    /// Latest requested action; newer renders replace older pending renders.
    pending: Option<OledAction>,
    active: bool,
    stop: bool,
}

impl OledWorker {
    fn spawn() -> Result<Self, String> {
        let shared = Arc::new((Mutex::new(WorkerShared::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("gamesense-oled".into())
            .spawn(move || worker_loop(worker_shared))
            .map_err(|e| format!("spawn gamesense OLED thread: {e}"))?;
        Ok(Self {
            shared,
            join: Some(join),
        })
    }

    fn submit(&self, action: OledAction) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        queue_action(&mut state, action);
        cvar.notify_one();
    }

    fn shutdown(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.stop = true;
            cvar.notify_one();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for OledWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn queue_action(state: &mut WorkerShared, action: OledAction) {
    state.active = matches!(&action, OledAction::RenderText(_));
    state.pending = Some(action);
}

fn worker_loop(shared: Arc<(Mutex<WorkerShared>, Condvar)>) {
    let (lock, cvar) = &*shared;
    let mut device: Option<ArctisNovaPro> = None;
    loop {
        let action = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.stop {
                    let restore = state.active
                        || matches!(state.pending.as_ref(), Some(OledAction::ReturnToUi));
                    state.pending = None;
                    state.active = false;
                    break restore.then_some(OledAction::ReturnToUi);
                }
                if let Some(action) = state.pending.take() {
                    break Some(action);
                }
                state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(action) = action else {
            break;
        };
        if let Err(e) = apply_action(&mut device, action) {
            eprintln!("coldsteel: gamesense: {e}");
        }
    }
}

pub struct GameSenseHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl Drop for GameSenseHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl GameSenseHandle {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub fn spawn(port: u16) -> Result<GameSenseHandle, String> {
    let server = bind(port)?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let join = thread::Builder::new()
        .name("gamesense".into())
        .spawn(move || {
            if let Err(e) = run(server, port, Some(thread_stop)) {
                eprintln!("coldsteel: gamesense: {e}");
            }
        })
        .map_err(|e| format!("spawn gamesense thread: {e}"))?;
    Ok(GameSenseHandle {
        stop,
        join: Some(join),
    })
}

pub fn serve(port: u16) -> Result<(), String> {
    let server = bind(port)?;
    println!("ColdSteel GameSense listener: http://127.0.0.1:{port}/");
    run(server, port, None)
}

fn bind(port: u16) -> Result<Server, String> {
    Server::http(("127.0.0.1", port)).map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))
}

fn run(server: Server, port: u16, stop: Option<Arc<AtomicBool>>) -> Result<(), String> {
    let mut engine = GameSenseEngine::new();
    let mut worker = OledWorker::spawn()?;
    loop {
        if stop
            .as_deref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            break;
        }
        match server.recv_timeout(POLL_INTERVAL) {
            Ok(Some(mut request)) => {
                let host_ok = header_value(&request, "Host")
                    .map(|host| allowed_host(host, port))
                    .unwrap_or(false);
                if !host_ok {
                    respond_json(
                        request,
                        403,
                        json!({"error": "invalid Host header; use 127.0.0.1 or localhost"})
                            .to_string(),
                    );
                    continue;
                }
                if header_value(&request, "Origin").is_some() {
                    respond_json(
                        request,
                        403,
                        json!({"error": "browser requests (Origin header) are not accepted"})
                            .to_string(),
                    );
                    continue;
                }
                if let Some(content_type) = header_value(&request, "Content-Type") {
                    let media = content_type.split(';').next().unwrap_or("").trim();
                    if !media.is_empty() && !media.eq_ignore_ascii_case("application/json") {
                        respond_json(
                            request,
                            415,
                            json!({"error": "Content-Type must be application/json"}).to_string(),
                        );
                        continue;
                    }
                }
                let method = request.method().as_str().to_ascii_uppercase();
                let path = request
                    .url()
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();
                let body = match read_body(&mut request) {
                    Ok(body) => body,
                    Err((status, message)) => {
                        respond_json(request, status, json!({"error": message}).to_string());
                        continue;
                    }
                };
                let (status, response, action) = engine.handle_request(&method, &path, &body);
                respond_json(request, status, response);
                if let Some(action) = action {
                    worker.submit(action);
                }
            }
            Ok(None) => {}
            Err(e) => eprintln!("coldsteel: gamesense: {e}"),
        }
        if let Some(action) = engine.idle_action(Instant::now()) {
            worker.submit(action);
        }
    }
    worker.shutdown();
    Ok(())
}

fn apply_action(device: &mut Option<ArctisNovaPro>, action: OledAction) -> Result<(), String> {
    if matches!(&action, OledAction::ReturnToUi) && device.is_none() {
        return Ok(());
    }
    if device.is_none() {
        *device = Some(ArctisNovaPro::open()?);
    }
    let result = apply_oled(device.as_ref().expect("device opened"), action);
    if result.is_err() {
        *device = None;
    }
    result
}

fn read_body(request: &mut Request) -> Result<String, (u16, &'static str)> {
    let mut body = Vec::new();
    request
        .as_reader()
        .take((MAX_BODY + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| (400, "read body failed"))?;
    if body.len() > MAX_BODY {
        return Err((413, "request body too large"));
    }
    String::from_utf8(body).map_err(|_| (400, "invalid JSON body"))
}

fn header_value<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.equiv(name))
        .map(|h| h.value.as_str())
}

fn allowed_host(host_header: &str, port: u16) -> bool {
    let host = host_header.trim();
    let (name, port_part) = match host.rsplit_once(':') {
        Some((name, p)) if !name.contains(':') => (name, Some(p)),
        _ => (host, None),
    };
    if !matches!(name, "127.0.0.1" | "localhost") {
        return false;
    }
    match port_part {
        Some(p) => p.parse::<u16>().ok() == Some(port),
        None => true,
    }
}

fn respond_json(request: Request, status: u16, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], b"application/json; charset=utf-8") {
        response = response.with_header(h);
    }
    let _ = request.respond(response);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(
        engine: &mut GameSenseEngine,
        path: &str,
        body: &str,
    ) -> (u16, String, Option<OledAction>) {
        engine.handle_request("POST", path, body)
    }

    fn render_text(action: Option<OledAction>) -> String {
        match action {
            Some(OledAction::RenderText(text)) => text,
            other => panic!("expected RenderText, got {other:?}"),
        }
    }

    #[test]
    fn metadata_bind_event_uses_datas_and_value() {
        let mut engine = GameSenseEngine::new();
        let (status, _, action) = post(
            &mut engine,
            "/game_metadata",
            r#"{"game":"csgo","game_display_name":"Counter-Strike"}"#,
        );
        assert_eq!(status, 200);
        assert!(action.is_none());

        let (status, _, action) = post(
            &mut engine,
            "/bind_game_event",
            r#"{"game":"csgo","event":"kill","handlers":[
                {"device-type":"base","mode":"static","datas":["ignored"]},
                {"device-type":"screened-128x40","mode":"screen","datas":["kills: {value}","second {value}"]}
            ]}"#,
        );
        assert_eq!(status, 200);
        assert!(action.is_none());

        let (status, body, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"csgo","event":"kill","data":{"value":3}}"#,
        );
        assert_eq!(status, 200);
        assert!(body.contains("ok"));
        assert_eq!(render_text(action), "KILLS: 3\nSECOND 3");
    }

    #[test]
    fn default_layout_and_frame_value() {
        let mut engine = GameSenseEngine::new();
        post(
            &mut engine,
            "/game_metadata",
            r#"{"game":"dota2","game_display_name":"Dota 2"}"#,
        );
        let (status, _, _) = post(
            &mut engine,
            "/bind_game_event",
            r#"{"game":"dota2","event":"kills","handlers":[{"device-type":"screened-128x40","mode":"screen"}]}"#,
        );
        assert_eq!(status, 200);
        let (_, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"dota2","event":"kills","data":{"frame":12}}"#,
        );
        assert_eq!(render_text(action), "DOTA 2\nKILLS: 12");
    }

    #[test]
    fn clamp_lines_and_width() {
        let mut engine = GameSenseEngine::new();
        post(
            &mut engine,
            "/game_metadata",
            r#"{"game":"g","game_display_name":"Game"}"#,
        );
        post(
            &mut engine,
            "/bind_game_event",
            r#"{"game":"g","event":"e","handlers":[{"device-type":"screened-128x40","mode":"screen","datas":["012345678901234567890123456789","2","3","4","5","6","7","8","9"]}]}"#,
        );
        let (_, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{"value":"x"}}"#,
        );
        let text = render_text(action);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), MAX_LINES);
        assert_eq!(lines[0], "012345678901234567890");
    }

    #[test]
    fn errors_for_invalid_json_and_unknown_routes() {
        let mut engine = GameSenseEngine::new();
        let (status, body, _) = engine.handle_request("GET", "/", "");
        assert_eq!(status, 404);
        assert!(body.contains("error"));

        let (status, _, _) = post(&mut engine, "/nope", "{}");
        assert_eq!(status, 404);

        let (status, body, _) = post(&mut engine, "/game_metadata", "{not json");
        assert_eq!(status, 400);
        assert!(body.contains("error"));

        let (status, _, _) = post(&mut engine, "/game_metadata", "[]");
        assert_eq!(status, 400);

        let (status, _, _) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"missing","event":"e","data":{"value":1}}"#,
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn heartbeat_removal_and_stop() {
        let mut engine = GameSenseEngine::new();
        post(
            &mut engine,
            "/game_metadata",
            r#"{"game":"g","game_display_name":"Game"}"#,
        );
        post(
            &mut engine,
            "/bind_game_event",
            r#"{"game":"g","event":"e"}"#,
        );
        let (_, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{"value":1}}"#,
        );
        assert!(action.is_some());

        let (status, _, action) = post(&mut engine, "/game_heartbeat", r#"{"game":"g"}"#);
        assert_eq!(status, 200);
        assert!(action.is_none());
        assert!(engine.idle_action(Instant::now() + Duration::from_secs(29)).is_none());

        let (status, _, action) = post(&mut engine, "/stop_game", r#"{"game":"g"}"#);
        assert_eq!(status, 200);
        assert_eq!(action, Some(OledAction::ReturnToUi));
        let (status, _, _) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{"value":1}}"#,
        );
        assert_eq!(status, 404);
        let (status, _, _) = post(&mut engine, "/remove_game", r#"{"game":"g"}"#);
        assert_eq!(status, 404);
        assert!(engine.idle_action(Instant::now() + Duration::from_secs(60)).is_none());
    }

    #[test]
    fn remove_game_clears_bindings_and_restores_ui() {
        let mut engine = GameSenseEngine::new();
        post(&mut engine, "/game_metadata", r#"{"game":"g"}"#);
        post(&mut engine, "/bind_game_event", r#"{"game":"g","event":"e"}"#);
        post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{}}"#,
        );
        let (status, _, action) = post(&mut engine, "/remove_game", r#"{"game":"g"}"#);
        assert_eq!(status, 200);
        assert_eq!(action, Some(OledAction::ReturnToUi));
        let (status, _, _) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{}}"#,
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn idle_action_fires_once_after_thirty_seconds() {
        let mut engine = GameSenseEngine::new();
        post(&mut engine, "/game_metadata", r#"{"game":"g"}"#);
        post(&mut engine, "/bind_game_event", r#"{"game":"g","event":"e"}"#);
        assert!(engine.idle_action(Instant::now()).is_none());
        post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{}}"#,
        );
        let now = Instant::now();
        assert!(engine.idle_action(now + Duration::from_secs(29)).is_none());
        assert_eq!(
            engine.idle_action(now + Duration::from_secs(30)),
            Some(OledAction::ReturnToUi)
        );
        assert!(engine.idle_action(now + Duration::from_secs(31)).is_none());
    }

    #[test]
    fn event_without_value_uses_empty() {
        let mut engine = GameSenseEngine::new();
        post(&mut engine, "/game_metadata", r#"{"game":"g"}"#);
        post(&mut engine, "/bind_game_event", r#"{"game":"g","event":"e"}"#);
        let (_, _, action) = post(&mut engine, "/game_event", r#"{"game":"g","event":"e"}"#);
        assert_eq!(render_text(action), "G\nE: ");
    }

    #[test]
    fn required_fields_and_types_validated_on_every_route() {
        let mut engine = GameSenseEngine::new();
        for path in [
            "/game_metadata",
            "/game_heartbeat",
            "/remove_game",
            "/stop_game",
        ] {
            for body in ["{}", r#"{"game":"  "}"#, r#"{"game":123}"#, "[]", "null", ""] {
                let (status, body, action) = engine.handle_request("POST", path, body);
                assert_eq!(status, 400, "{path} {body}");
                assert!(body.contains("error"));
                assert!(action.is_none());
            }
            let (status, _, _) = engine.handle_request("POST", path, "{oops");
            assert_eq!(status, 400, "{path} invalid json");
        }
        for body in [
            r#"{"game":"g"}"#,
            r#"{"event":"e"}"#,
            r#"{"game":"","event":"e"}"#,
            r#"{"game":"g","event":7}"#,
        ] {
            let (status, _, _) = post(&mut engine, "/bind_game_event", body);
            assert_eq!(status, 400, "{body}");
        }
        for body in [
            r#"{"event":"e"}"#,
            r#"{"game":"g"}"#,
            r#"{"game":null,"event":"e"}"#,
        ] {
            let (status, _, _) = post(&mut engine, "/game_event", body);
            assert_eq!(status, 400, "{body}");
        }
        let (status, _, _) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{}}"#,
        );
        assert_eq!(status, 404);
        let (status, _, _) = post(&mut engine, "/game_heartbeat", r#"{"game":"missing"}"#);
        assert_eq!(status, 404);
        let (status, _, _) = post(&mut engine, "/stop_game", r#"{"game":"missing"}"#);
        assert_eq!(status, 404);
        let (status, _, _) = post(&mut engine, "/remove_game", r#"{"game":"missing"}"#);
        assert_eq!(status, 404);
        assert!(engine.handle_request("GET", "/game_event", "{}").0 == 404);
        assert!(engine.handle_request("PUT", "/stop_game", "{}").0 == 404);
        assert!(post(&mut engine, "/game_event?x=1", "{}").0 == 400);
    }

    #[test]
    fn non_screen_handlers_fall_back_to_default_layout() {
        let mut engine = GameSenseEngine::new();
        post(
            &mut engine,
            "/game_metadata",
            r#"{"game":"g","game_display_name":"My Game"}"#,
        );
        let (status, _, _) = post(
            &mut engine,
            "/bind_game_event",
            r#"{"game":"g","event":"e","handlers":[
                {"device-type":"base","mode":"screen","datas":["base"]},
                {"device-type":"screened-128x40","mode":"static","datas":["static"]},
                {"device-type":"screened-128x40","mode":"screen","datas":[]},
                {"device-type":"screened-128x40","mode":"screen","datas":["ok", 4]},
                {"device-type":"screened-128x40","mode":"screen"}
            ]}"#,
        );
        assert_eq!(status, 200);
        let (status, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"g","event":"e","data":{"value":"One"}}"#,
        );
        assert_eq!(status, 200);
        assert_eq!(render_text(action), "MY GAME\nE: ONE");
    }

    #[test]
    fn screen_handler_case_insensitive_and_value_types() {
        let mut engine = GameSenseEngine::new();
        let (status, _, _) = post(&mut engine, "/game_metadata", r#"{"game":"g"}"#);
        assert_eq!(status, 200);
        let (status, _, _) = engine.handle_request(
            "post",
            "/bind_game_event",
            r#"{"game":"g","event":"score","handlers":[
                {"device-type":"Screened-128x40","mode":"SCREEN","datas":["pts={value}"]}
            ]}"#,
        );
        assert_eq!(status, 200);
        for (data, expected) in [
            (r#"{"value":42}"#, "PTS=42"),
            (r#"{"value":"abc"}"#, "PTS=ABC"),
            (r#"{"value":true}"#, "PTS=TRUE"),
            (r#"{"value":null}"#, "PTS="),
            (r#"{"frame":"7"}"#, "PTS=7"),
        ] {
            let body = format!(r#"{{"game":"g","event":"score","data":{data}}}"#);
            let (status, _, action) = post(&mut engine, "/game_event", &body);
            assert_eq!(status, 200, "{data}");
            assert_eq!(render_text(action), expected, "{data}");
        }
    }

    #[test]
    fn stop_game_keeps_other_games_bindings() {
        let mut engine = GameSenseEngine::new();
        for game in ["a", "b"] {
            post(
                &mut engine,
                "/game_metadata",
                &format!(r#"{{"game":"{game}","game_display_name":"Game {game}"}}"#),
            );
            post(
                &mut engine,
                "/bind_game_event",
                &format!(
                    r#"{{"game":"{game}","event":"e","handlers":[{{"device-type":"screened-128x40","mode":"screen","datas":["{game} {{value}}"]}}]}}"#
                ),
            );
        }
        // Bindings alone (without metadata) still belong to the game for removal.
        post(&mut engine, "/bind_game_event", r#"{"game":"c","event":"e"}"#);
        let (status, _, action) = post(&mut engine, "/stop_game", r#"{"game":"c"}"#);
        assert_eq!(status, 200);
        assert_eq!(action, Some(OledAction::ReturnToUi));
        assert_eq!(post(&mut engine, "/stop_game", r#"{"game":"c"}"#).0, 404);

        let (status, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"b","event":"e","data":{"value":2}}"#,
        );
        assert_eq!(status, 200);
        assert_eq!(render_text(action), "B 2");

        let (status, _, action) = post(&mut engine, "/remove_game", r#"{"game":"a"}"#);
        assert_eq!(status, 200);
        assert_eq!(action, Some(OledAction::ReturnToUi));
        let (status, _, action) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"b","event":"e","data":{"value":3}}"#,
        );
        assert_eq!(status, 200);
        assert_eq!(render_text(action), "B 3");
        let (status, _, _) = post(
            &mut engine,
            "/game_event",
            r#"{"game":"a","event":"e","data":{"value":3}}"#,
        );
        assert_eq!(status, 404);
    }

    #[test]
    fn host_header_validation_accepts_only_loopback() {
        assert!(allowed_host("127.0.0.1:27301", 27301));
        assert!(allowed_host("localhost:27301", 27301));
        assert!(allowed_host("localhost", 27301));
        assert!(!allowed_host("127.0.0.1:27302", 27301));
        assert!(!allowed_host("evil.example:27301", 27301));
        assert!(!allowed_host("127.0.0.1.evil.example", 27301));
        assert!(!allowed_host("[::1]:27301", 27301));
        assert!(!allowed_host("", 27301));
    }

    #[test]
    fn oled_queue_coalesces_to_latest_action() {
        let mut state = WorkerShared::default();
        queue_action(&mut state, OledAction::RenderText("first".into()));
        queue_action(&mut state, OledAction::RenderText("second".into()));
        assert!(state.active);
        assert_eq!(state.pending, Some(OledAction::RenderText("second".into())));
        queue_action(&mut state, OledAction::ReturnToUi);
        assert!(!state.active);
        assert_eq!(state.pending, Some(OledAction::ReturnToUi));
        queue_action(&mut state, OledAction::RenderText("third".into()));
        assert!(state.active);
        assert_eq!(state.pending, Some(OledAction::RenderText("third".into())));
    }
}
