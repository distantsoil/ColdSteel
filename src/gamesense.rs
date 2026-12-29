//! GameSense-compatible loopback HTTP listener that renders game events on the OLED.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tiny_http::{Header, Request, Response, Server};

use crate::device::{oled_generation, ArctisNovaPro, OledGeneration};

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
    // The last request and the visible game can differ while a draw is pending.
    latest: Option<String>,
    activity: HashMap<String, Instant>,
}

impl GameSenseEngine {
    pub fn new() -> Self {
        Self {
            games: HashMap::new(),
            bindings: HashMap::new(),
            latest: None,
            activity: HashMap::new(),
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
        self.latest = Some(game.to_string());
        self.activity.insert(game.to_string(), Instant::now());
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
        if let Some(last) = self.activity.get_mut(game) {
            *last = Instant::now();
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
        self.activity.remove(game);
        if self.latest.as_deref() != Some(game) {
            return ok();
        }
        self.latest = None;
        (200, json!({"ok": true}).to_string(), Some(OledAction::ReturnToUi))
    }

    /// Returns `ReturnToUi` once after 30s without events following a render.
    pub fn idle_action(&mut self, now: Instant) -> Option<OledAction> {
        self.activity.retain(|_, last| now.saturating_duration_since(*last) < IDLE_TIMEOUT);
        if self.activity.contains_key(self.latest.as_ref()?) {
            return None;
        }
        self.latest = None;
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
        OledAction::RenderText(text) => device
            .draw_game(&text, device.oled_generation()?, || true)
            .map(|_| ()),
        OledAction::ReturnToUi => device.release_game(),
    }
}

struct OledWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

struct PendingDraw {
    game: String,
    text: String,
    generation: OledGeneration,
}

struct WorkerShared {
    dir: PathBuf,
    engine: GameSenseEngine,
    pending: Option<PendingDraw>,
    stop: bool,
}

impl WorkerShared {
    fn new(dir: PathBuf) -> Self {
        Self { dir, engine: GameSenseEngine::new(), pending: None, stop: false }
    }

    fn handle(&mut self, method: &str, path: &str, body: &str) -> (u16, String) {
        let (status, response, action) = self.engine.handle_request(method, path, body);
        match action {
            Some(OledAction::RenderText(text)) => {
                self.pending = None;
                let generation = match oled_generation(&self.dir) {
                    Ok(generation) => generation,
                    Err(err) => {
                        eprintln!("coldsteel: gamesense: {err}");
                        return (500, json!({"error":"OLED state unavailable"}).to_string());
                    }
                };
                self.pending = Some(PendingDraw {
                    game: self.engine.latest.clone().expect("render game"),
                    text,
                    generation,
                });
            }
            Some(OledAction::ReturnToUi) => self.pending = None,
            None => {}
        }
        (status, response)
    }

    fn should_restore(&self, game: &str) -> bool {
        self.stop || self.engine.activity.get(game).is_none_or(|last| last.elapsed() >= IDLE_TIMEOUT)
    }
}

impl OledWorker {
    fn spawn_with(
        dir: PathBuf,
        open: impl FnMut() -> Result<ArctisNovaPro, String> + Send + 'static,
    ) -> Result<Self, String> {
        let shared = Arc::new((Mutex::new(WorkerShared::new(dir)), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("gamesense-oled".into())
            .spawn(move || worker_loop(worker_shared, open))
            .map_err(|e| format!("spawn gamesense OLED thread: {e}"))?;
        Ok(Self { shared, join: Some(join) })
    }

    fn handle(&self, method: &str, path: &str, body: &str) -> (u16, String) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let response = state.handle(method, path, body);
        cvar.notify_one();
        response
    }
}

impl Drop for OledWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        cvar.notify_one();
        if let Some(join) = self.join.take() {
            if join.join().is_err() {
                eprintln!("coldsteel: gamesense: OLED worker panicked");
            }
        }
    }
}

fn worker_loop(
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
    mut open: impl FnMut() -> Result<ArctisNovaPro, String>,
) {
    let (lock, cvar) = &*shared;
    let mut device = None;
    let mut visible: Option<(String, OledGeneration)> = None;
    let mut retry_at: Option<Instant> = None;
    let mut retry_delay = Duration::from_millis(250);
    loop {
        let (draw, stopping) = {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.stop {
                    if visible.is_none() {
                        return;
                    }
                    break (None, true);
                }
                if state.engine.idle_action(Instant::now()).is_some() {
                    state.pending = None;
                }
                if let Some(draw) = state.pending.take() {
                    break (Some(draw), false);
                }
                let mut deadline = state.engine.activity.values().min().map(|t| *t + IDLE_TIMEOUT);
                if visible.as_ref().is_some_and(|(game, _)| state.should_restore(game)) {
                    let Some(retry) = retry_at.filter(|at| *at > Instant::now()) else {
                        break (None, false);
                    };
                    deadline = Some(deadline.map_or(retry, |idle| retry.min(idle)));
                }
                state = if let Some(at) = deadline {
                    let wait = at.saturating_duration_since(Instant::now());
                    cvar.wait_timeout(state, wait).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    cvar.wait(state).unwrap_or_else(|e| e.into_inner())
                };
            }
        };

        // Keep the generation across reconnects. A failed second report still
        // leaves a partial display; a failed first report never claims ownership.
        let releasing = draw.is_none();
        let result = (|| {
            if device.is_none() {
                device = Some(open()?);
            }
            let dev = device.as_ref().expect("device opened");
            let previous = visible.as_ref().map(|(_, generation)| *generation);
            dev.game_owner.set(previous);
            if let Some(draw) = draw {
                let result = dev.draw_game(&draw.text, draw.generation, || {
                    let state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    state.pending.is_none() && !state.should_restore(&draw.game)
                });
                match dev.game_owner.get() {
                    Some(owner) if Some(owner) != previous => visible = Some((draw.game, owner)),
                    None => visible = None,
                    _ => {}
                }
                result.map(|_| ())
            } else {
                dev.release_game()?;
                visible = None;
                Ok(())
            }
        })();
        if releasing && result.is_err() {
            retry_at = Some(Instant::now() + retry_delay);
            retry_delay = (retry_delay * 2).min(IDLE_TIMEOUT);
        } else {
            retry_at = None;
            retry_delay = Duration::from_millis(250);
        }
        if let Err(e) = result {
            device = None;
            eprintln!("coldsteel: gamesense: {e}");
        }
        if stopping {
            return;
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
            if let Err(e) = listen(server, port, &thread_stop) {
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
    let stop = crate::stop::on_terminate();
    println!("ColdSteel GameSense listener: http://127.0.0.1:{port}/");
    listen(server, port, stop)
}

fn bind(port: u16) -> Result<Server, String> {
    Server::http(("127.0.0.1", port)).map_err(|e| format!("bind 127.0.0.1:{port}: {e}"))
}

fn listen(server: Server, port: u16, stop: &AtomicBool) -> Result<(), String> {
    let worker = OledWorker::spawn_with(crate::config::config_dir(), ArctisNovaPro::open)?;
    run(server, port, stop, worker);
    Ok(())
}

fn run(server: Server, port: u16, stop: &AtomicBool, worker: OledWorker) {
    while !stop.load(Ordering::SeqCst) {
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
                let (status, response) = worker.handle(&method, &path, &body);
                respond_json(request, status, response);
            }
            Ok(None) => {}
            Err(e) => eprintln!("coldsteel: gamesense: {e}"),
        }
    }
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
        assert!(action.is_none());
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
        assert!(action.is_none());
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
    fn another_games_heartbeat_does_not_keep_the_display_alive() {
        let mut engine = GameSenseEngine::new();
        post(&mut engine, "/game_metadata", r#"{"game":"a"}"#);
        post(&mut engine, "/bind_game_event", r#"{"game":"b","event":"e"}"#);
        post(&mut engine, "/game_event", r#"{"game":"b","event":"e"}"#);
        let last = Instant::now() + IDLE_TIMEOUT;
        engine.activity.insert("b".into(), last);
        assert_eq!(post(&mut engine, "/game_heartbeat", r#"{"game":"a"}"#).0, 200);
        assert!(engine.idle_action(last).is_none());
        assert_eq!(engine.idle_action(last + IDLE_TIMEOUT), Some(OledAction::ReturnToUi));
        assert!(post(&mut engine, "/stop_game", r#"{"game":"b"}"#).2.is_none());
    }

    #[test]
    fn cancelling_a_pending_game_does_not_restore_over_the_visible_game() {
        let dir = crate::fsutil::TempDir::new("pending");
        let mut state = WorkerShared::new(dir.to_path_buf());
        for game in ["a", "b"] {
            let body = format!(r#"{{"game":"{game}","event":"e"}}"#);
            state.handle("POST", "/bind_game_event", &body);
            state.handle("POST", "/game_event", &body);
        }
        assert_eq!(state.pending.as_ref().unwrap().game, "b");
        state.handle("POST", "/stop_game", r#"{"game":"b"}"#);
        assert!(state.pending.is_none());
        assert!(!state.should_restore("a"));
        state.handle("POST", "/stop_game", r#"{"game":"a"}"#);
        assert!(state.should_restore("a"));
    }

    #[test]
    fn failed_release_retries_without_a_new_game_event() {
        use crate::device::tests::{device_in, test_device, MockTransport};
        let (tx, rx) = std::sync::mpsc::channel();
        let mut mock = MockTransport::new();
        mock.feature_signal = Some(tx.clone());
        mock.fail_feature = Some(Mutex::new(2));
        let (dir, first) = test_device(mock);
        let recovered = MockTransport::new();
        let writes = recovered.shared_writes();
        let mut attempts = [
            Ok(first),
            Err("device temporarily unavailable".into()),
            Ok(device_in(&dir, recovered)),
        ].into_iter();
        let worker = OledWorker::spawn_with(dir.to_path_buf(), move || {
            let attempt = attempts.next().unwrap();
            if attempts.len() == 0 {
                tx.send(()).unwrap();
            }
            attempt
        }).unwrap();
        let body = r#"{"game":"g","event":"e"}"#;
        worker.handle("POST", "/bind_game_event", body);
        worker.handle("POST", "/game_event", body);
        let report = || rx.recv_timeout(Duration::from_secs(3)).unwrap();
        report();
        report();
        worker.handle("POST", "/stop_game", body);
        report();
        drop(worker);
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0][1], crate::protocol::CMD_OLED_RETURN_TO_UI);
    }

    #[test]
    fn termination_waits_for_the_render_and_releases_the_display_once() {
        use crate::device::tests::{test_device, MockTransport};
        let mut mock = MockTransport::new();
        let writes = mock.shared_writes();
        let (tx, rx) = std::sync::mpsc::channel();
        mock.feature_signal = Some(tx);
        let (dir, device) = test_device(mock);
        let mut device = Some(device);
        let worker =
            OledWorker::spawn_with(dir.to_path_buf(), move || Ok(device.take().unwrap())).unwrap();
        let body = r#"{"game":"g","event":"e"}"#;
        worker.handle("POST", "/bind_game_event", body);
        worker.handle("POST", "/game_event", body);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let stop = AtomicBool::new(true);
        run(bind(0).unwrap(), 0, &stop, worker);
        let writes = writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0][1], crate::protocol::CMD_OLED_RETURN_TO_UI);
    }
}
