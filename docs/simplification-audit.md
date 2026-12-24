# Simplification audit

Taken at commit `bf72e66` (0.2.0), before the Windows and macOS work. It covers
over-engineering only: what to delete, merge or replace. Usage was checked with
grep; line counts are estimates. Nothing here has been applied except the items
marked **done**.

Potential: about 5,000 lines, or 2,500 if the web panel and soak script stay.

## Needs a decision

| Item | Lines | Trade-off |
| --- | --- | --- |
| Delete the web panel (`src/web.rs`, `src/webui/`, `coldsteel serve`) | 1,880 | Undocumented and duplicated by the GUI and CLI, but it removes a subcommand |
| Delete `scripts/soak-linux.sh` | 565 | Nothing references it; keep it if it is your pre-release check |
| Drop `profile watch` | 50 | `mix run` already watches setups |
| Build eframe with `glow` instead of `wgpu` | 0 | About 36 fewer locked packages; changes the renderer, so test each OS |

## Safe cleanups, biggest first

| Item | Lines |
| --- | --- |
| Integration tests that repeat unit tests in `profiles.rs`, `presets.rs`, `config.rs` (move unique asserts first) | 380 |
| `sonar_presets.rs`: 8 of 28 preset bodies are exact copies | 330 |
| `gui.rs`: `master_strip`, `channel_strip`, `mic_strip` into one strip | 230 |
| `TempDir` test helper copied 11 times | 200 |
| Atomic file write copied 8 times | 130 |
| `transport.rs`: hand-written Windows FFI, replace with the `windows` crate | 120 |
| `App` setters repeat the checks in `mixer::set_*` | 100 |
| `gui.rs`: EQ filter editor written twice | 95 |
| `gui.rs`: repeated "store new mixer state" match, 17 sites | 90 |
| File-lock helpers with per-OS branches, use `std::fs::File::lock` (**done** for `mixer.lock`) | 90 |
| `gui.rs`: four custom sliders share a scaffold | 80 |
| Public functions nothing calls: `save_current_profile`, `current_noise_control`, `channel_purpose`, `pipewire_config_path` | 75 |
| `gui.rs`: five identical integer sliders; replay status block written twice | 135 |
| `graph_fingerprint`: compare `render_graph` output instead | 65 |
| `home_dir`, `PATH` lookup, clock and liveness helpers written 2 to 4 times | 85 |
| `device.rs`: three identical request functions | 45 |

## Bugs found on the way

1. **Possible data loss.** Every atomic-write copy deletes the good file when
   `rename` fails, then retries. If the retry fails too, the saved settings are
   gone. `rename` already replaces files on Windows, so the fallback can go.
2. README said `coldsteel update`; the command needs `check` or `install`. **Done.**
3. "Open folder" ran `xdg-open` on macOS. **Done.**
