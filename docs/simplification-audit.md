# Simplification audit

Taken at commit `bf72e66` (0.2.0), before the Windows and macOS work. It covers
over-engineering only: what to delete, merge or replace. Usage was checked with
grep; line counts are estimates. Items marked **done** have been applied.

Potential: about 5,000 lines, or 2,500 if the web panel and soak script stay.

## Needs a decision

| Item | Lines | Trade-off |
| --- | --- | --- |
| Delete the web panel (`src/web.rs`, `src/webui/`, `coldsteel serve`) | 1,880 | Undocumented and duplicated by the GUI and CLI, but it removes a subcommand |
| Delete `scripts/soak-linux.sh` | 565 | Nothing references it; keep it if it is your pre-release check |
| Drop `profile watch` | 50 | `mix run` already watches setups |
| Build eframe with `glow` instead of `wgpu` | 0 | About 36 fewer locked packages; changes the renderer, so test each OS |

## Safe cleanups, biggest first

| Item | Lines | Status |
| --- | --- | --- |
| Integration tests that repeat unit tests in `profiles.rs`, `presets.rs`, `config.rs` (move unique asserts first) | 380 | **done** |
| `sonar_presets.rs`: 8 of 28 preset bodies are exact copies | 330 | **done** |
| `gui.rs`: `master_strip`, `channel_strip`, `mic_strip` into one strip | 230 | **done** |
| `TempDir` test helper copied 11 times | 200 | **done** |
| Atomic file write copied 8 times | 130 | **done** |
| `transport.rs`: hand-written Windows FFI, replace with the `windows` crate | 120 | **kept**: device access, needs a headset to test |
| `App` setters repeat the checks in `mixer::set_*` | 100 | **kept**: they set the web panel's error codes, so decide that first |
| `gui.rs`: EQ filter editor written twice | 95 | **done** |
| `gui.rs`: repeated "store new mixer state" match, 17 sites | 90 | **done** |
| File-lock helpers with per-OS branches, use `std::fs::File::lock` | 90 | **done** |
| `gui.rs`: four custom sliders share a scaffold | 80 | **kept**: merging them would not be clearer |
| Public functions nothing calls: `save_current_profile`, `current_noise_control`, `channel_purpose`, `pipewire_config_path` | 75 | **done** |
| `gui.rs`: five identical integer sliders; replay status block written twice | 135 | **done** |
| `graph_fingerprint`: compare `render_graph` output instead | 65 | **done** |
| `home_dir`, `PATH` lookup, clock and liveness helpers written 2 to 4 times | 85 | **done** |
| `device.rs`: three identical request functions | 45 | **done** |

## Bugs found on the way

1. **Possible data loss.** Every atomic-write copy deletes the good file when
   `rename` fails, then retries. If the retry fails too, the saved settings are
   gone. `rename` already replaces files on Windows, so the fallback can go.
   **Done:** one shared `fsutil::write_atomic`. Saving also no longer replaces a
   mixer or preset file that could not be read.
2. README said `coldsteel update`; the command needs `check` or `install`. **Done.**
3. "Open folder" ran `xdg-open` on macOS. **Done.**
