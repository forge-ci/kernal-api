# GFX backend facade

`kernal_api::gfx` lets an application open a window and draw an
immediate-mode UI without depending on, or naming, any GUI backend. This
records the decisions; the rustdoc on `src/gfx/` is the API reference.

## Features

| Feature    | Adds                                                                    |
| ---------- | ----------------------------------------------------------------------- |
| `gfx`      | The neutral vocabulary only. No dependencies. `run` returns `NoBackend`. |
| `gfx-egui` | `gfx` plus the private egui backend: egui for layout, a pure-Rust CPU rasterizer, and a native window host per platform (Win32, AppKit through objc2, X11 through x11rb, Wayland through smithay-client-toolkit). No GPU, no eframe, winit or wgpu. |
| `gfx-gl` | Optional OpenGL 3.3 via EGL for Linux top-level Wayland and X11 windows. |
| `gfx-bench` | Opt-in X11 timing and input driver for a fixture app. |

None is default. Every backend crate is an optional `dep:` and lives in
`OWNED_IMPLEMENTATION_CRATES`, so the `kernal_api_boundary` Dylint rejects a
client that depends on or names one, and rejects this crate if it puts one in
a public type position or `pub use`s one.

### Accelerated presentation

Use `gfx-gl` to send clipped meshes and atlas updates directly to OpenGL.
Compare clipped shapes before tessellation. Unchanged frames skip drawing
and swapping. Repair the union of changed bounds since the back buffer was
last used, based on EGL buffer age. Only report the latest damage to EGL.
When the driver reports zero age, keep one RGBA8 renderbuffer on the GPU
and blit it to the window. Allocation failure falls back to full redraws.
Full atlas replacement, changes to other textures, exposure and backing
storage changes force a complete draw. New glyphs appended to the existing
font atlas only require drawing the changed shapes.

On X11, a child drawable grows with spare capacity and shrinks when less
than half a dimension remains in use. The top-level window clips that
drawable and still receives the input. Layout uses the exact window size.
This avoids creating a new driver swapchain for every pixel of a drag.
The host keeps the Wayland connection alive through surface destruction.
If EGL setup fails, a software driver is detected or `LIBGL_ALWAYS_SOFTWARE=1`
is set, the existing CPU path handles the window. Offscreen snapshots and
requested captures always rasterize in software for reproducibility.

The software renderer fills constant-color triangles in scanline spans.
It keeps inclusive shared edges and the original floating-point bilinear
sample order. Pixel-aligned atlas quads sample glyphs directly when their
coordinates guarantee identical rounded values. Regions of at least 32,768
pixels can use a shared pool capped at 24 workers and the available
parallelism. Each band owns complete rows, uses global sample positions
and draws meshes in submission order. Small regions use the same code
sequentially.

The frame host compares clipped shapes before tessellation. It retains
an unchanged prefix as a single background layer for large repairs, with
a 32 MiB limit. Resizing, exposure or switching targets requires a full
presentation. Local X11 servers with MIT-SHM 1.2 can read a sealed shared
buffer painted in native BGRA order. Other X11 connections receive cropped
PutImage uploads. Wayland converts RGBA into the compositor's memory slot.
With `gfx-bench`, set `KERNAL_VERIFY_DAMAGE=1` to compare repaired pixels
to a full software render. Disable verification for timed runs.

### Live timing

Enable `gfx-bench` alongside the desired renderer. For example, run
`env -u WAYLAND_DISPLAY KERNAL_FRAME_BENCH=resize_burst soldr cargo run --release --features gfx-bench,gfx-gl --example gfx-frame-count`.
Use a real X11 display. Set `BENCH_HIDPI=1` for 1920×1200 at 1.5×.
The host runs five warmups then 100 frames (10 at 2 Hz for idle), injecting
scroll or resize input and synchronizing with the X server after presentation.
The client provides the content. Hermes desktop-native's `e2e/bench.py` drives
all five cases with real widgets and appends tokens for streaming.
The result fields are case, HiDPI, p50/p95/p99 active ms, paced FPS,
process CPU percent and mean layout, paint and presentation ms. Paint includes
tessellation and resize setup. Presentation includes the GPU completion fence.

## Public vocabulary

| Concern | Facade type | Decision |
| --- | --- | --- |
| App / event loop ownership | `gfx::run(WindowOptions, impl App) -> Result<(), GfxError>` | `run` owns the event loop on the calling thread (the main thread on macOS) until the window closes. One window per `run`; `run` may be called again on the same thread after it returns (a resident app opens a fresh window per show). No async: a GUI loop is not a Tokio task. |
| Window description | `WindowOptions` (builder): title, size, resizable, decorations, always-on-top, transparent, click-through, `Placement` (`Default`, `Centered`, `At`, `Monitor`, `Dock { edge: Edge, thickness }`), initial `Theme` | Fields are private; the builder is the contract, so fields can be added without breaking callers. |
| App shell layout | `Frame::pane(&PaneOptions, ..)`; `PaneOptions::fixed(id, Edge, size)`, `::resizable(id, Edge, initial, min, max)`, `::fit(id, Edge)`, `.fill(Color)`, `.padding(f32)`, `.divider(bool)`; `ScrollOptions::fill(id)`; `Frame::scroll_rows(&ScrollOptions, row_height, rows, ..)`; `Frame::region(&RegionStyle, ..)`; `Frame::tracked(..) -> Tracked<R> { inner, rect }`; `Theme::window_margin` | Panes are carved from the edges of the space left and bound their children; a fill scroll region takes what remains. See "App shell". |
| Variants and focus | `Frame::button_with(&str, ButtonKind::{Standard, Primary, Secondary, Subtle, Ghost})`, `Frame::sized_label(&str, f32, TextStyle)`, `Theme::selection`, `Frame::set_auto_focus(bool)`, `Frame::focus_next_field()` | Still tokens and roles, not a style tree. See "App shell". |
| Headless input | `Harness::new(&WindowOptions)`, `Harness::with_options(&WindowOptions, &SnapshotOptions)`, `push(Event)`, `pointer_move`, `pointer_button`, `scroll`, `key`, `text`, `step`, `run`, `advance`, `click`, `click_text`, `find_text -> Option<Rect>`, `find_all_text`, `snapshot`, `clipboard`, `set_clipboard`, `closed` | The snapshot path with input: no window, a simulated clock, a clipboard the harness holds. See "Headless input harness". |
| Drop-down panels | `Frame::show_panel(&PanelOptions) -> Result<(), GfxError>`, `App::panel(&mut Frame)`, `Event::PanelDismissed`, `PanelOptions::new(w, h).edge(Edge).offset(f32)`, `Capabilities::panels` | One panel at a time, beside a running dock. See "Panels". |
| Dock length | `WindowOptions::dock_length(DockLength::{Full, Fixed(f32)})`, `WindowOptions::dock_align(DockAlign::{Start, Center, End})`, `Frame::set_dock_length(DockLength) -> Result<(), GfxError>` | Default `Full` (today's behaviour). A shorter dock still reserves exactly its thickness; panel offsets are measured from the dock's start. See "Docks". |
| Frame lifecycle | `App::frame(&mut Frame)` once per frame; `App::close_requested() -> bool` | Immediate mode: the app owns all state; a frame is a pure function of state plus events. `Frame::close`, `Frame::request_repaint`, `Frame::request_repaint_after(Duration)` drive the loop. |
| Layout metrics | `Frame::pixels_per_point()`, `Frame::text_width(&str, size) -> f32`, `Frame::line_height(size) -> f32`, `Frame::available_width() -> f32`, `Frame::available_height() -> f32` | Plain logical-pixel `f32`s, read per frame. See "Layout metrics". |
| Widget subset | `label`, `heading`, `button`, `button_click` (which pointer button: `Some(PointerButton::Secondary)` for a context click), `primary_button`, `secondary_button`, `radio`, `toggle`, `text_field`, `secret_input`, `secret_input_labelled`, `slider`, `separator`, `space`, `horizontal`, `vertical`, `right_aligned`, `card`, `code_box`, `icon`, `scroll`, `list`, `selectable_row` | The intersection every candidate backend can render. Each interactive widget returns "acted on this frame" as `bool`; no widget handles or response objects. See "Provisional widget set". |
| Input | `Frame::events() -> &[Event]`: `Key`, `Text`, `PointerMoved`, `PointerButton`, `PointerLeft`, `Scroll` (pixels), `Focused`, `Screenshot`, `PanelDismissed` | Logical pixels, delivery order. `Frame::request_screenshot()` captures the window mesh with the software renderer and delivers it in a later frame as `Event::Screenshot { width, height, rgba }` (physical pixels, straight-alpha sRGB); it works wherever the renderer does, including llvmpipe, so CI can prove what was drawn. Backend-specific events (IME, touch, accessibility, clipboard) are dropped, not passed through. |
| Theme tokens | `Theme { mode, accent, background, foreground, panel, text_size, spacing, corner_radius }`, `Color`; builders `with_mode/with_accent/with_background/with_foreground/with_panel`, `for_panel()` | Tokens, not a style tree. A backend maps them onto its own style system. `foreground` overrides body text; `panel` fills drop-down panels (`for_panel()` is the theme a panel surface draws with: `background` replaced by `panel`). Added for talos-bar's `[theme]` config: `#[non_exhaustive]`, so callers outside the crate build a `Theme` from `default()`/`with_mode()` and the builders. |
| Windowless render | `gfx::snapshot(&WindowOptions, &mut impl App) -> Result<Snapshot, GfxError>`; `Snapshot::{width, height, rgba}` | Lays the UI out at `options.size` (one pixel per point) over three input-less settling frames and paints it offscreen. No window, no compositor, so it works on a locked or display-less session where `request_screenshot` cannot. Same pixel layout as `Event::Screenshot`; fields are private. It draws what a **focused** window shows (see "Snapshot parity"). Placement is ignored, so a `Dock` renders on any host. |
| Cross-thread repaint | `Frame::waker() -> Waker`, `Waker::wake()` (`Clone + Send + Sync`) | The only way a worker thread reaches the event loop. See "Chat-grade widgets". |
| Clipboard | `Frame::copy_text(&str)`; Ctrl/Cmd+C, X, V in text fields, areas and selected label text | Text only. The app never reads the clipboard; paste arrives in the focused field. |
| Steered scrolling | `Frame::scroll_with(&ScrollOptions, ..) -> Scrolled<R>`; `ScrollOptions::new(id, height).stick_to_bottom(bool).scroll_to_bottom(bool)` | For transcripts and logs. |
| Rich text | `Frame::markdown(&str) -> MarkdownOutput`, `Frame::markdown_with(&str, &MarkdownOptions)`; `MarkdownOptions::new().streaming(bool)`; `MarkdownOutput::link` | A CommonMark subset parsed in-tree; a clicked link is reported, never opened. |
| Capability query | `gfx::capabilities() -> Capabilities` of `Support::{Supported, BestEffort, Unsupported}` | `run` validates options against it first and fails with `GfxErrorKind::Unsupported`; it never silently degrades. |

Every public enum and `Capabilities` is `#[non_exhaustive]`. The frame
context is a facade struct with a private, feature-selected implementation
field; there is no public backend trait and no `impl` of a backend trait for
a facade type.

## When frames happen

A frame is one call to `App::frame`. Within `run`, it happens only when the
windowing system lets the window draw:

- On first show, on input, after `Frame::request_repaint` (or a backend
  repaint for `set_theme` / `request_screenshot`), **if** the window is being
  painted.
- A Wayland **dock** (and its panel) is paced by the compositor: after each
  present it waits for the `wl_surface.frame` callback before running the
  next frame. A surface the compositor is not painting (locked session,
  hidden output) gets no callback, so **no frames run at all** until it is
  painted again; `request_repaint` cannot override this, and a pending
  `request_screenshot` is delivered only when frames resume. See issue #561
  for the trace, taken when ordinary windows behaved the same way.
- An ordinary Wayland window (`src/platform_linux/gfx_window.rs`) renders
  into a `wl_shm` buffer whenever a frame is due and does not wait for frame
  callbacks, so frames run on request.
- X11 and Xvfb have no frame callbacks either, so frames run on request.

A frame is requested from another thread with a `gfx::Waker` (see
"Chat-grade widgets"): it interrupts the host's event loop, which is
otherwise asleep until input or the next deadline.

`Frame::request_repaint_after(d)` asks for a frame no later than `d` from
now: the backend wakes the app no later than this; a compositor that is not
drawing the window may still withhold frames. It is a deadline, not a
continuous repaint, so an idle clock costs one frame per tick instead of one
per vblank. Request it again every frame that still needs the timer. On the
dock path the deadline schedules the next frame directly; on the window path
it is the backend's scheduled repaint.

Observed on the unlocked host `wayland-0` session (KWin 6.7.4, issue #561),
with `examples/gfx-frame-count.rs` for 5 s: `request_repaint` every frame ran
262 frames; `request_repaint_after(1s)` ran 10 (startup plus one per
second). The same window while the session was locked ran 1 frame in 10 s.

So `App::frame` is not a timer. A frame means "the window may be drawn now".
App logic that must make progress while a window is unpainted (IPC refresh,
timeouts) belongs on another thread. Pixels that are needed regardless of
the compositor come from `gfx::snapshot`, which never opens a window.

## Snapshot parity

`gfx::snapshot` and a live window run the same `draw` over the same theme, so
for the same app, size and focus state they produce the same pixels.
`examples/gfx-parity.rs` renders one popover-shaped UI both ways. Under
`kwin_wayland --virtual` the two 640x400 captures differ in 260 of 256,000
pixels, every one by less than 8 of 255 in each channel, all on glyph edges
(antialiasing). That measurement predates the CPU rasterizer; a window and
a snapshot now share one renderer. Geometry, insets and widget states are
identical.

The one input that changes the picture is **keyboard focus**. A snapshot is
laid out as a focused window: the text field that takes focus draws its
focus outline and cursor. A window without keyboard focus draws the same
field dark with no outline. An earlier windowed capture taken under a locked
session, where the window never got keyboard focus, looked different for
that reason alone. Rendering the snapshot with focus off reproduces it.

### Snapshots need no GPU

A snapshot is painted by the same `SoftwareRenderer`
(`src/gfx_egui/rasterizer.rs`) that paints a window, into memory. There is no
adapter to choose and no environment variable to set: it works in CI
containers and on display-less hosts as is.

## Docks

`Placement::Dock { edge, thickness }` asks for a panel that spans one screen
edge and makes the desktop reserve that space, so maximised windows stop
short of it. It is the shape a status bar needs, and it is a different
surface kind from a window on every host:

| Host | Native shape | Space reserved? | `dock` / `dock_monitor` / `dock_relocation` | `panels` |
| --- | --- | --- | --- | --- |
| Linux, Wayland with `zwlr_layer_shell_v1` (KWin, wlroots compositors) | layer-shell surface, anchored to the edge, exclusive zone = thickness | yes | `Supported` | `Supported` |
| Windows | borderless topmost window registered as a shell AppBar (`SHAppBarMessage`) | yes, the AppBar band | `Supported` | `Unsupported` |
| macOS | borderless window at `NSStatusWindowLevel` on the screen's visible frame | **no**: AppKit has no exclusive zone | `BestEffort` | `Unsupported` |
| Linux, GNOME (Mutter has no layer-shell), X11; every other host | none | — | `Unsupported` | `Unsupported` |

**Windows and macOS: a dock is an ordinary window.** On those hosts a dock is
a property of a top-level window, so `src/gfx_egui/window_dock.rs` runs it
through the native window host like any window (same `FrameHost`, `draw`,
`FrameImp`) and the host's `gfx_dock.rs` makes the native calls after the
window exists:

- **Windows** registers the window as an AppBar (`ABM_NEW`), negotiates its
  band of the chosen monitor (`GetMonitorInfoW` rectangle, thickness scaled by
  the monitor's effective DPI, since the AppBar protocol is in physical
  pixels) with `ABM_QUERYPOS`, commits it with `ABM_SETPOS`, moves the window
  there topmost without activating it, and releases the band with
  `ABM_REMOVE` when the window closes. An AppBar reserves the whole edge, so a
  `DockLength::Fixed` dock reserves the full band and shortens only the
  window. Monitors are named by their device name (`\\.\DISPLAY1`); the
  primary is the default. The shell's `ABN_*` notifications are not handled:
  a taskbar moved while the dock runs is accounted for at the next
  `set_monitor` / `set_dock_length`.
- **macOS** raises the window to status-bar level, on every Space and outside
  the window cycle, along the edge of the screen's `visibleFrame` (below the
  menu bar, beside the system Dock). Nothing is reserved: other windows can
  be placed or maximised under it. That is why it is `BestEffort`, not
  `Supported`. The window is an `NSWindow`, not an `NSPanel`, so a click
  may still activate the app. Monitors are named by `NSScreen.localizedName`;
  the primary is the menu-bar screen.

Neither has panels: those are extra layer surfaces of the Linux dock, and
`show_panel` returns `Unsupported` there as `Capabilities::panels` says.

`capabilities().dock` is fixed per host on Windows and macOS. On Linux it is
decided per session: the first call
connects to `WAYLAND_DISPLAY` once and looks for the layer-shell global.
`run` returns `GfxErrorKind::Unsupported` with the exact reason, for example
`Placement::Dock: not a Wayland session (no reachable WAYLAND_DISPLAY)`.

**Why it is a separate surface path.** An ordinary Wayland window is an
`xdg_toplevel`, and a `wl_surface` that has taken the xdg role can never take
the layer-shell role a dock needs. So a dock cannot be made from the
`gfx::run` window path at all.

**What it is instead.** `src/platform_linux/gfx_dock.rs` opens its own
Wayland connection and layer surface with smithay-client-toolkit, and the
software rasterizer paints each frame into a `wl_shm` buffer. The frame
itself is the egui backend's `draw` and `FrameImp`, so an `App` cannot tell
which path it runs on: widgets, theme, `Event::Pointer*`, `Scroll`,
`request_repaint`, `request_screenshot` and `close` all behave the same.
Frames are paced by `wl_surface.frame`. The dock never takes keyboard focus
(`KeyboardInteractivity::None`), so it gets no key or text events; its
panels do (see "Panels"). This is the same structure as voxtype's
`voxtype-osd-native`.

Proven under `kwin_wayland --virtual` (1280x800, on a private D-Bus):
`examples/gfx-dock.rs` configures at 1280x36 and draws its label and clock.
KWin's scripting API reports `MaximizeArea x=0 y=36 w=1280 h=764` and the
dock at `0,0 1280x36`, and a maximised window placed at `0,36 1280x764`.
KWin's own screenshot shows the bar above that window's title bar.

**Shorter than the edge.** `WindowOptions::dock_length(DockLength::Fixed(px))`
(or `Frame::set_dock_length` while running, for a dock sized to its content
with `text_width`) makes the dock `px` long, placed by `dock_align`. The
desktop must still reserve exactly the thickness, never more and never a
gap-free screen. `zwlr_layer_shell_v1` only honours an exclusive zone on a
surface anchored to one edge, or to an edge and both edges perpendicular to
it; a corner anchor reserves nothing. So `Center` anchors to its edge alone
(the compositor centres it) and `Start`/`End` stay anchored across the edge
and are shortened by a margin computed from the output's logical size
(learned from `wl_surface.enter`; until then the dock is full length). The
length is clamped to the edge. `PanelOptions::offset` is measured from the
dock's start, so a panel still opens under the widget the app measured.

Proven under `kwin_wayland --virtual` with `examples/gfx-dock.rs --fit
start|center|end` (237 px of content) on a 1280x800 output: the dock is at
`0,0 1280x36` full, `0,0 237x36` start, `521.5,0 237x36` centre and
`1043,0 237x36` end, and KWin's `MaximizeArea` is `x=0 y=36 w=1280 h=764` in
all four cases: 36 px reserved, once.

## Layout metrics

For layouts that must decide what fits (a dock dropping zones that do not):

- `Frame::text_width(text, size)`: the width of `text` on one line, no
  wrapping, in the backend's body font at `size` logical pixels, which is the
  font `label` draws with. Measured by the backend's own text layout, never
  from fixed per-character metrics. The empty string is `0`.
- `Frame::line_height(size)`: the height of one line in that font.
- `Frame::available_width()` / `available_height()`: the space left at the
  current layout position. At the top level of a frame this is the real
  surface size (for a dock, the size the compositor assigned, not
  `WindowOptions::size`) less the panel margin; inside `horizontal` or
  `scroll` it is what remains there.

All four are per-frame values: they follow the active theme's text style and
the current surface, so read them in the frame that uses them and do not
cache them across theme or size changes.

## Provisional widget set

`Frame::secret_field(&mut String, multiline)` is an append-only credential
editor. It renders only bullets (and multiline line breaks), accepts paste and
committed IME text, and erases Backspace bytes without retaining undo history.
Paste is Command+V (Ctrl+V on Linux and Windows, Cmd+V on macOS) or
Shift+Insert: the native host reads the system clipboard (`CF_UNICODETEXT`,
the general `NSPasteboard`, the X11 `CLIPBOARD` selection, or the Wayland
selection offer) only in response to that key and delivers it as one paste.
The X11/Wayland PRIMARY selection is never read, and a clipboard larger than
1 MiB is dropped rather than truncated (#772). A right-click on the secret
field or `text_field` focuses it and opens a menu with a single **Paste** item
that reads the clipboard the same way; it never offers Copy or Cut (#773).
There is no copy, reveal or accessibility plaintext. It takes focus when none
exists, limits input to 65536 UTF-8 bytes, prevents field keys from also
activating buttons, and zeroizes text in both backend and facade events, even
when unfocused.
`Frame::secret_input(&mut String, multiline) -> SecretInput` is the same field
reporting `changed` and `submitted`. It takes focus on the first frame it is
drawn, paints a caret after the bullets while focused (solid for 500 ms after an
edit, then 530 ms on / 530 ms off, driven by `request_repaint_after`), and sets
`submitted` on Enter (Ctrl/Cmd+Enter when multiline). Enter, Space and
Backspace are consumed so they cannot activate a button; Escape is not, so the
caller can read it from `Frame::events()` and cancel.
`Frame::clear_keyboard_focus()` lets a rejected submission return focus to the
next drawn field. Draw the field before other interactive widgets and read events afterwards.
Callers must zeroize
their own buffer when the request completes or is cancelled. This is not a
promise to erase OS clipboard contents or input-method memory.

Added for result lists (the talos-bar search popover is the first consumer):

- `Frame::scroll(height, |f| ..)`: a vertical region `height` logical pixels
  tall and layout-wide; taller content is clipped and scrolls (wheel, drag,
  bar). No horizontal scrolling. `Frame::scroll_with` adds a stable id,
  stick-to-bottom and a jump to the bottom (see "Chat-grade widgets").
- `Frame::list(|f| ..)`: the list convention. Rows are stacked with
  `Theme::spacing / 2` between them; groups are split with `separator`. No
  other list styling exists, so consumers do not invent any.
- `Frame::selectable_row(text, selected) -> bool`: a full-width row,
  accent-filled when `selected`, with the backend's hover/press feedback;
  `true` when clicked. Selection state is the app's. On the frame a row
  becomes selected it scrolls itself into the enclosing `scroll`, so arrow-key
  navigation keeps the selection visible while a wheel scroll away from a
  selection that has not changed is left alone.
- `text_field` focus: when nothing holds keyboard focus, the first text field
  in a frame takes it, so a single-field window types immediately. There is no
  explicit focus API yet.

Keyboard navigation is the app's: read `Key::ArrowUp`/`ArrowDown`/`Enter`
from `Frame::events` and move `selected`. Rows identify themselves by layout
position, which is enough for a list rebuilt each frame.

## Panels

A bar needs drop-downs under its own cells (a task list under the tasks
cell, an agenda under the clock): borderless, above ordinary windows,
anchored to the screen edge the bar is on, opened and closed by the bar.
`Placement::At` cannot express that on Wayland (the compositor ignores client
positions for toplevels), and `run` drives exactly one window, so panels are
their own capability:

```rust
impl App for Bar {
    fn frame(&mut self, frame: &mut Frame<'_>) {
        if frame.events().iter().any(|e| matches!(e, Event::PanelDismissed)) {
            self.open = false;
        }
        if frame.button("Tasks") { self.open = !self.open; }
        if self.open {
            let panel = PanelOptions::new(420.0, 300.0).edge(Edge::Top).offset(112.0);
            // Every frame it stays up; Err(Unsupported) off a dock.
            let _ = frame.show_panel(&panel);
        }
    }
    fn panel(&mut self, frame: &mut Frame<'_>) {
        // the panel's own frame: its events, its size
    }
}
```

- **Immediate mode.** The dock frame calls `show_panel` on every frame the
  panel should be visible; a frame that does not call it closes it. Changing
  the options resizes or moves it. `App::panel` draws it, with its own events
  (positions relative to the panel). One panel at a time.
- **Placement.** Anchored to `edge` at `offset` along it, with a zero
  exclusive zone, so the compositor keeps it clear of the dock's reserved
  space: a top panel opens directly under a top dock.
- **Focus and dismissal.** The panel asks for keyboard focus on demand. It
  receives named keys (`Escape`, arrows, Enter, Tab, Home/End, Page keys,
  Backspace/Delete, Space), mapped from evdev codes, and typed text: the
  compositor's XKB keymap is compiled with libxkbcommon, loaded at run time
  (`src/platform_linux/gfx_keymap.rs`), so a `text_field`
  in a panel types in the user's layout. Shortcuts (Ctrl/Alt/Super held)
  type nothing. A held key repeats on the client, as Wayland requires, at the
  delay and rate the compositor sends in `wl_keyboard.repeat_info` (the
  desktop's keyboard settings; 600 ms and 25/s until it arrives, rate 0 turns
  it off). Text keys and Backspace/Delete/arrows/Home/End/Page keys repeat;
  Escape, Enter and Tab do not, so a held Enter submits once. Nested KWin
  sends 50/s after 250 ms: a 1 s hold typed about 38 characters. A
  host without libxkbcommon gets named keys only. When focus moves to another window (a click
  away), the backend closes the panel and the next `App::frame` sees
  `Event::PanelDismissed`. Input to the panel also schedules a dock frame, so
  state the panel changed (Esc) reaches `frame` at once.
- **Where.** `Capabilities::panels` equals `Capabilities::dock`: on Linux it
  is a second `zwlr_layer_shell_v1` surface (layer `top`) of the same
  connection, rendered with its own shm buffers, egui context and frame
  clock. `show_panel` returns `Unsupported` from an
  app not run as a dock (an ordinary window, `snapshot`) and on hosts without
  docks. A panel's content can still be snapshotted by rendering the same
  drawing code in `App::frame` of a `snapshot`.

Proven under `kwin_wayland --virtual` (1280x800) with talos-bar-rs and real
EIS input: a click on the bar's tasks cell mapped a panel KWin reports at
`x=112 y=36 w=420 h=520` (`active=true`), Esc removed it, a click on the
clock mapped one at `x=180 y=36 w=460 h=293`, and a click into a maximised
window behind it dismissed it.

## Monitors and translucency

**Which monitor.** `WindowOptions::monitor(Monitor)` says which output a
`Placement::Dock` (and every panel it opens) appears on:
`Monitor::Primary` (the default: the desktop's choice) or
`Monitor::Named("HDMI-A-1")`, the connector name the desktop gives the
output. `Capabilities::dock_monitor` reports it, exactly where `dock` is. On
the layer-shell path the dock reads the outputs' names on a private queue of
its own connection before creating its surface, and creates the layer surface
(and panels) on the matching output.

A named monitor that is not connected at start-up falls back to the
desktop's choice instead of failing: a bar that will not start while its
monitor sleeps or is unplugged is worse than a bar on the wrong monitor, and
the Qt talos-bar made the same call. The fallback is not silent: the backend
writes one line to stderr naming the outputs it did find, and the app gets
`Event::Monitor { name, fallback: true }`. Every dock gets
`Event::Monitor { name, fallback }` once it is shown, naming the output it
landed on. The backend does not move back by itself when the named output
reappears; an app that wants that watches `Frame::monitors` and calls
`Frame::set_monitor` (talos-bar does).

**Moving a running dock.** `Frame::monitors()` lists the outputs as
`MonitorInfo { name, current }` (no entry is called primary: Wayland gives
clients no such notion), and `Frame::set_monitor(Monitor)` moves the dock
after the frame. A name not in the list is `GfxErrorKind::UnknownMonitor` and
changes nothing; off a dock (snapshot, ordinary windows, `App::panel`) the list
is empty and the call is `Unsupported`, as `Capabilities::dock_relocation`
says. A layer surface's output is fixed when it is created, so the backend
destroys the main surface (the compositor drops its exclusive zone on the old
output) and creates it again on the new one, with the same shape, theme,
egui context and renderer (so uploaded textures survive); an open panel is
closed with `Event::PanelDismissed`, and `Event::Monitor { fallback: false }`
follows on the new output. Under the same two-output nested KWin,
`gfx-dock --cycle 4` moved the dock four times: `MaximizeArea` went from
`Virtual-0 0,36 1280x764 / Virtual-1 1280,0 1280x800` to
`Virtual-0 0,0 1280x800 / Virtual-1 1280,36 1280x764` and back, each time.

Proven under `kwin_wayland --virtual --output-count 2` (two 1280x800
outputs, `Virtual-0` at 0,0 and `Virtual-1` at 1280,0): with
`Monitor::Named("Virtual-1")` the dock is at `1280,0 1280x36` on
`Virtual-1`, KWin's `MaximizeArea` is `x=1280 y=36 w=1280 h=764` there and
unchanged on `Virtual-0` (`x=0 y=0 w=1280 h=800`), and a panel opens on
`Virtual-1`. With `Named("HDMI-A-9")` the dock falls back to `Virtual-0`.

**Translucency.** `WindowOptions::transparent(true)` composites the surface
with premultiplied alpha and clears it to the theme's background colour
*including its alpha* (the panel colour for panels); the central panel then
draws no fill of its own, so the alpha is applied once. Widgets and text
stay opaque. Without a theme background the surface is fully clear, as
before. Under nested KWin a dock and a panel with background
`rgba(32,35,38,179)` (70%) over a window whose pixels are `239,240,241`
captured as `93,97,99`; solving `out = a*S + (1-a)*D` per channel gives
`a = 0.705, 0.698, 0.700` against the requested `179/255 = 0.702`.

## Chat-grade widgets

Added for a native chat UI (a transcript that streams model output, a
composer, copy buttons). `examples/gfx-widgets.rs chat` shows them together;
its scene (`tests/support/gfx_widgets.rs`, `ChatPanel`) is also rendered by
the offscreen tests.

**`Waker`.** `Frame::waker()` returns a `Clone + Send + Sync` handle whose
`wake()` schedules a frame from any thread, exactly like
`Frame::request_repaint` on the UI thread. It is egui's own repaint request
reaching the host's wake callback: a self-pipe on X11, a calloop ping on
Wayland, a posted message on Windows, a main-queue dispatch on macOS. Wakes
coalesce into the next frame. After the window closes a wake does nothing
(the host disconnects the callback when it is dropped), and under `snapshot`
there is no loop to wake. A layer-shell dock and its panel have the same
ping; a wake there still waits for the compositor's frame callback.

**Clipboard.** The native hosts do not run `egui-winit`, so `FrameHost`
performs its key translation: Command+C / Ctrl+Insert become egui's `Copy`
event, Command+X / Shift+Delete become `Cut`, and Command+V / Shift+Insert
ask the host for a paste (`Command` is Ctrl on Linux and Windows, Cmd on
macOS). A text field, a text area or selected label text answers with the
text, `Frame::copy_text` produces the same request, and the host puts it on
the system clipboard: `CF_UNICODETEXT`, the general `NSPasteboard`, X11
`CLIPBOARD` ownership (answering `TARGETS`, `UTF8_STRING`,
`text/plain;charset=utf-8` and `STRING`; no `INCR`, so a text larger than
one request is refused), or a Wayland `wl_data_source` set with the serial
of the latest key or button press and written from a short-lived thread so
a slow reader cannot stall the UI. On X11 and Wayland the window serves the
text, so it is gone when the window closes unless a clipboard manager kept
it. PRIMARY is never written, and the secret fields never copy.

**`scroll_with`.** `ScrollOptions::new(id, height)` names the region, so its
position survives widgets appearing above it. `stick_to_bottom(true)` starts
at the end and follows growing content until the user scrolls up; scrolling
back down, or `scroll_to_bottom(true)` for one frame, resumes following.
`Scrolled { inner, at_bottom, offset, content_height }` lets the app draw a
"jump to latest" affordance. Dragging the content does not scroll these
regions, so text in them can be selected by dragging.

**`markdown`.** `src/gfx_egui/markdown.rs` is a small parser written for
model output; no dependency was added for it. It reads paragraphs (soft and
hard breaks), ATX headings, `*`/`_` emphasis and strong emphasis by
CommonMark's delimiter rules, `~~strikethrough~~`, inline code, fenced code
blocks, nested bullet and numbered lists, block quotes, inline links,
`<autolinks>` and bare `http(s)://` addresses, thematic breaks and pipe
tables (column alignment is ignored). Setext headings, indented code,
reference links, footnotes and HTML are drawn as the text they are; an image
is drawn as a link with its alt text. Bold is drawn by a second glyph pass
(the default fonts have no bold face), as `styled_label` does.

- *Selection and links.* Each paragraph is one egui label, so text is
  selectable across blocks and copies with Ctrl+C. A click is mapped to the
  character under the pointer; if that character belongs to a link,
  `MarkdownOutput::link` carries its target. Nothing is opened by the
  backend: the text is untrusted and the app owns the policy. A fenced block
  has a Copy button that copies its text.
- *Streaming.* `MarkdownOptions::streaming(true)` reads the last block
  leniently: an unterminated fence is a code block, an unterminated emphasis
  or code marker styles the rest of the block instead of showing, a marker
  at the very end is held back, a table is a table as soon as its delimiter
  row starts, and a link whose target is incomplete shows its text. The
  remaining reflows are structural (a paragraph that turns out to be a list
  item or a table header on its next line).
- *Cost.* The text is split into top-level pieces at blank lines (outside
  fences, before an unindented line). Each piece is parsed once and kept by
  content hash together with its laid-out galleys for the current width and
  style; a streamed reply re-parses only its last piece. A piece outside the
  clip rectangle is not drawn: its remembered size is allocated instead.
  Pieces not drawn for four frames are dropped. Per frame, what remains for
  a settled transcript is one hash of its text and one rectangle test per
  piece.
- *Bounds.* Every scan is linear or capped (link text 1,000 bytes, link
  target 2,000, emphasis pairing 1,024 tokens, container nesting 12, tables
  64 columns), and any byte sequence parses without panicking, including
  every prefix of a document.

### Composer

`Frame::text_area_with(&mut String, &TextAreaOptions) -> TextAreaOutput` is
`text_area` with the options a message composer needs:
`TextAreaOptions::new().placeholder("Message").rows(1, 8).submit_on_enter(true)`.

- It uses the interface font unless `monospace(true)`.
- `rows(min, max)`: the area is `min` rows tall, grows with its text up to
  `max`, and scrolls inside itself beyond that. Without it the area grows
  without limit.
- `submit_on_enter(true)`: Enter sets `TextAreaOutput::submitted` and leaves
  the text alone, with no trailing newline; Shift+Enter inserts the
  newline. The app sends and clears the text, or ignores the press. Enter
  on the keypad counts. Without the option Enter inserts a newline.

## App shell

A chat window is a sidebar, a transcript and a composer, and each needs a
bounded size of its own. `Frame::pane` carves a strip off one edge of the
space the layout has left and lays its contents out inside it; what is
added afterwards goes in the remainder. So panes come first and the main
content last:

```rust
frame.pane(&PaneOptions::resizable("sidebar", Edge::Left, 240.0, 160.0, 420.0).fill(side), |f| {
    f.scroll_with(&ScrollOptions::fill("sessions"), |f| sessions(f));
});
frame.pane(&PaneOptions::fit("composer", Edge::Bottom).padding(8.0), |f| composer(f));
frame.scroll_with(&ScrollOptions::fill("transcript").stick_to_bottom(true), |f| transcript(f));
```

- *Sizes.* `fixed` is exact; `resizable` is dragged by its inner edge
  within its limits and remembered by id for the life of the window; `fit`
  is as tall as its content, one frame late when the content grows (a
  composer gaining a line). A pane clips content that does not fit.
- *Bounded children.* A left or right pane is as tall as the space left, so
  a `ScrollOptions::fill` region inside it scrolls inside the pane.
  `ScrollOptions::fill(id)` is "as tall as what this layout has left when
  the region is drawn": it needs nothing measured, and so is never a frame
  late. It must be the last thing in its layout; declare what goes below it
  as a bottom pane first. (`ScrollOptions::new(id, height)` stays for a
  region of a known height in the middle of a layout.)
- *Order matters.* A pane takes its strip from what is left when it is
  called: a left pane declared before a bottom pane runs the full height,
  declared after it stops above the strip. Call `pane` from the window's
  top-level layout or directly inside another pane, before widgets are
  added beside it.
- *Edges.* The window keeps a margin around its content. Set
  `Theme::window_margin` to `Some(0.0)` for pane fills that reach the
  window's edge, and give each pane its own `padding`.
- *Resize grab.* The grab zone straddles the pane's inner edge. Content
  that starts exactly at that edge and takes presses itself (selectable
  text) wins on its side of the line; padding on the neighbour keeps the
  whole zone free.

`Frame::scroll_rows(&ScrollOptions, row_height, rows, |f, index| ..)` is
the same region over rows of one fixed height, laying out only those in
view: a frame costs what the region's height costs, whatever the length of
the list. Each row gets a box exactly `row_height` tall; rows out of view
are not drawn, so they cannot scroll themselves into view on selection.
Rows of differing heights stay in `scroll_with`, where `markdown` already
skips the drawing of blocks out of view.

`Frame::region(&RegionStyle, ..)` is the plain box: optional fill, one-pixel
border, corner radius and padding, hugging its content or `full_width`. It
is what a message bubble or a banner is made of; `Frame::card` remains the
themed one. `Frame::separator` is the hairline.

`Frame::tracked(|f| ..) -> Tracked<R>` lays its contents out as usual and
reports the rectangle they took (`rect`, logical pixels from the window's
top-left, the units of pointer events) next to the closure's result
(`inner`). It is how an app anchors something to a widget and how a
`Harness` test clicks a widget that has no text to find.

**Variants.** `Frame::button_with(text, ButtonKind)` adds `Subtle` (soft
fill, no border) and `Ghost` (nothing until hovered) to the three existing
buttons. `Frame::sized_label(text, size, TextStyle)` is a styled label at an
explicit size in logical pixels, for section headers and display headings.
`Theme::selection` separates the fill of a selected row and of selected
text from `Theme::accent`, which keeps the primary button, links and the
active widget; unset, it is the accent, as before.

**Focus.** By default a text field, text area or secret field takes
keyboard focus when nothing has it, which suits a prompt with one field and
is wrong for an app with a search box above its composer.
`Frame::set_auto_focus(false)` turns that off for the window (a secret
field then no longer takes focus on its first frame either), and
`Frame::focus_next_field()` gives focus to the next field drawn in the same
frame: call it right before the field, on the frame something should focus
it. A click focuses a field either way.

## Headless input harness

`gfx::snapshot` shows what an app draws before anyone touches it.
`gfx::Harness` is the same path with input, so a consumer can test its own
UI (click this, type that, did the right thing appear) without a compositor:

```rust
let mut harness = Harness::new(&WindowOptions::new("test").size(400.0, 300.0))?;
harness.run(&mut app, 2);                      // lay out
assert!(harness.click_text(&mut app, "Send")); // find the caption, click its centre
harness.text("hello");                         // typed into the focused field
harness.step(&mut app);
assert!(harness.find_text("hello").is_some());
let pixels = harness.snapshot();               // RGBA8 of the last frame
```

- *Input* is the facade's own `Event` vocabulary (`push`), with shorthands
  for a pointer move, a button, the wheel, a key press-and-release and typed
  text. Queued events reach the next `step`, in order. `click` is move,
  press, release and one settling frame, each in a frame of its own, which
  is what a widget needs to see a click.
- *Time* is simulated: a step is 1/60 s and `advance` adds more. Nothing
  reads the wall clock, so a run is reproducible, and two runs over the
  same input produce the same pixels.
- *Clipboard* is a string the harness holds. Command+C, X and V, a field's
  context menu and `Frame::copy_text` act on it as they act on the system
  clipboard in a window; the translation is the code `FrameHost` runs.
- *Finding widgets* is by drawn text: `find_text` scans what the last frame
  painted and returns the visible part of the first match in logical
  pixels, or `None` when the text was not drawn or is entirely clipped
  (scrolled out of a region). It sees text only: for an icon-only button or
  an empty field, have the app record `Frame::tracked(..).rect`. Text a backend draws from
  several runs (a markdown sentence with a bold word in it) is found run by
  run, not across them.
- `gfx::snapshot` is three input-less harness frames, so the two cannot
  drift apart.

Not simulated: window-manager behaviour (resize, placement, docks and
panels as surfaces, monitors), `Waker` delivery from another thread (a wake
has nothing to interrupt; step again instead), IME composition, and the
native hosts' own event translation, which the per-platform tests cover.

## Deliberately not portable

- **Custom painting / renderer access.** No canvas, mesh, texture or
  renderer handle. Exposing one would make the renderer the contract.
- **Backend widgets, layouts, IDs and response objects.** Anything outside the
  subset needs a facade widget first.
- **Fine-grained styling.** Arbitrary fonts and strokes; per-label colour,
  semantic role, strong and small text are portable (see below).
- **Multiple windows / viewports, menus, tray, dialogs.** (A dock's one
  drop-down panel is the exception; see "Panels".) `system-tray` and
  `webview` remain separate capabilities.
- **Window-manager behaviour.** Docks are their own capability (see "Docks").
  Transparency, click-through, always-on-top and
  absolute placement are `BestEffort` under egui: the native window host
  forwards the request and the compositor may refuse (Wayland ignores client
  positioning; transparency needs a compositor). Monitor selection is
  `Unsupported` under egui: no window host implements it.
- **Raw window handles.** Embedding a foreign surface is not in the facade.

## The egui backend

`src/gfx_egui/` (private, `gfx-egui`) is egui 0.34 without eframe, winit or
wgpu:

- `runner.rs` holds `FrameHost`, the neutral per-window state: an
  `egui::Context`, the app, the pending input events and the software
  renderer. One `render(width, height, scale)` call runs an egui pass and
  rasterizes it into an RGBA buffer. It also does what `egui-winit` would:
  turns the paste, copy and cut shortcuts into egui's clipboard events and
  collects the text a frame copied.
- `rasterizer.rs` is the pure-Rust CPU renderer for egui's meshes. Every
  frame redraws the whole window, so a widget that can skip work it does not
  show (`Frame::markdown`) does.
- The window itself is the platform's own:
  `src/platform_{linux,macos,win}/gfx_window.rs` create it, translate native
  input into egui events, present the buffer (`wl_shm`, X11 `PutImage`,
  `CGImage`, GDI), and own the clipboard. They sit in the platform trees, as
  the platform-boundary rule requires; everything under `src/gfx_egui/` is
  host-neutral.
- `offscreen.rs` runs the same pass with no window for `gfx::snapshot`.
- `mod.rs` and `widgets.rs` implement `FrameImp`, the crate-private widget
  surface the facade's `Frame` forwards to; `input.rs` translates egui events
  to `gfx::Event`, and theme tokens become `egui::Visuals`/`Style`.

## A second backend

A backend (Slint, a native shell) is a sibling private module
`src/gfx_<name>/` behind feature `gfx-<name>` that provides the same
crate-private surface the egui module does: `capabilities()`, `run()`, and a
`FrameImp` with the widget methods. `src/gfx/mod.rs` selects it by feature
alongside `gfx_egui`, and adds a `BackendKind` variant. Facade types do not
change. Retained-mode toolkits implement the immediate-mode subset by diffing
the frame's widget sequence against the previous frame; that cost is theirs,
not the facade's.

Per the house rule (no trait without two real backends), the backend surface
is a crate-private convention today. When the second backend lands, the
shared shape becomes a private `trait Backend`, still never public. Enabling
two backend features at once is a decision for that PR (compile error vs.
priority order); today there is only one.

## Stability

- Stable: the feature names, `run`/`App` shape, `WindowOptions` builder
  methods, `Capabilities`/`Support`, `GfxErrorKind`, `Color`/`ThemeMode`.
- Provisional: the widget subset (will grow), `Event`/`Key` coverage, the
  `Theme` token list, and the `BestEffort` classification per host.

## Utility-panel widgets

`Frame::enabled(enabled, |f| ...)` scopes every interactive control and returns
its closure's value. It follows the existing `horizontal`/`list` closure style
instead of adding a parallel enabled variant of every control. Nested `true`
cannot override a disabled parent. Disabled fields neither auto-focus nor edit,
including `secret_field`; raw input events remain visible for app-owned
shortcuts, which must independently honour application state.

`Frame::styled_label(text, TextStyle { role, color, strong, small })` styles one
non-interactive label. `TextStyle::default()` is primary body text.
`TextRole::{Primary, Secondary, Success, Warning, Danger, Accent}` resolve through
`Theme::role_color`; `small` uses 75% of the body size. An explicit `color`
overrides the role and makes contrast the caller's responsibility. The egui
backend synthesizes strong weight with a small offset glyph pass; its native
`strong` option only changes colour and would discard this distinction. Semantic
foregrounds are opaque and corrected toward black or white when needed to
maintain WCAG AA's 4.5:1 against `Theme::background_color()`, including custom
opaque fills. Transparent backgrounds require checking the composited pixels.

`Frame::status(text, role)` draws a coloured dot and a text label. It is
non-interactive, does not take focus, and exposes its actual text rather than
encoding status only in colour. A dot avoids the conflicting foreground/fill
contrast of coloured pills. Keep meaningful words such as “Ready” or “Building”
in the text. Contrast unit tests cover every role on both palettes and custom
fills.

`Frame::grid(id, &[Column { width, align: ColumnAlign::Left | Right }], |g| ...)`
returns `Result<R, GfxError>`. Each `g.cell(|f| ...)` advances a column; the last
column starts the next row. Widths are explicit logical pixels, excluding theme
spacing, so numeric columns stay stable even when values change. Text wraps;
keep controls within the requested width. Rows grow to their tallest cell and
an incomplete last row is allowed. IDs must be stable and unique in their
layout. Empty columns and non-positive/non-finite widths return `InvalidOptions`
before invoking the body. Caller-selected widths may exceed the window; select
narrower columns or a stacked layout for small windows.

`Frame::progress(fraction, Option<&str>)` draws a determinate bar followed by
plain text (the supplied text, or a percentage). Adjacent text stays readable
regardless of the bar's fill. Finite fractions clamp to 0..=1; NaN/infinity draw
zero. Indeterminate animation is deliberately left out of this minimal API.

`Frame::with_tooltip(text, |f| ...)` attaches a tooltip to the contents' bounding
rectangle and returns its result, including for disabled controls. Put one
control in the wrapper for a tooltip about one control. Essential status or
instructions should remain visible text; hover is supplementary.

`Frame::sparkline(samples, height, role)` draws a layout-wide line mini-chart
using the backend painter. Finite samples auto-scale, constants are centred,
and non-finite samples break the line; empty/one-sample inputs have no segments.
Invalid heights draw nothing. Provide a text summary alongside the chart for
accessibility. No painter, geometry or backend response is exposed publicly.

`ThemeMode::FollowSystem` tracks the preference reported by the window backend
and falls back to dark when unknown. `gfx::system_theme() -> Option<ThemeMode>`
returns the last observation from a live window (`Dark` or `Light` only), not an
OS probe: `None` before a report, without a backend, or on unsupported desktops.
Snapshots do not update the observation and use dark for an unknown preference.
System-theme changes reported by the native window host update the palette on its next frame.
The independent layer-shell dock path does not report a system preference yet.

### Example and fixture parity

`examples/gfx-widgets.rs` draws a compact status panel using every new widget.
Its scene is shared with the offscreen unit tests. Run:

```console
soldr cargo run --example gfx-widgets --features gfx-egui -- snapshot /tmp/widgets.pam
soldr cargo run --example gfx-widgets --features gfx-egui -- snapshot /tmp/widgets-light.pam light
soldr cargo run --example gfx-widgets --features gfx-egui -- window /tmp/widgets-window.pam
```

Like `gfx-parity`, live capture uses `request_screenshot` after settling and
requires a compositor that paints the window. Headless capture uses `snapshot`.
Reference PNG generation and visual inspection are still pending: the worker's
Soldr dependency builds stalled before the example could link. Generate and
commit dark and light captures before considering this change validated. These
should be visual references, not exact cross-adapter pixel goldens;
antialiasing may differ as described above. The headless test checks both
palettes, painted content and the panel's bottom margin; deterministic backend
tests check interaction state and grid geometry.

### Native utility seams

`WindowOptions::decorations(false)` and `always_on_top(true)` already exist.
Raising an existing window from a tray callback needs an externally held,
thread-safe window control/wakeup handle; `run` currently owns one blocking
event loop and exposes no such handle. This is a separate lifecycle API design.

The `system-tray` facade currently implements Linux StatusNotifierItem/ksni;
Windows and macOS explicitly return `Unsupported`. Linux has three fixed menu
entries. Runtime icon updates and a checked “Start at login” entry require
changes to the concrete native tray implementations and an application-owned
login-setting/event contract. They are deferred here to keep this additive gfx
change inside its assigned files. macOS template icons cannot be enabled through
the current unsupported backend; there is no macOS tray crate to configure.

This feature PR does not bump the package version. `soldr-ui` needs a published
release containing these APIs (next patch after the current 0.1.41 is 0.1.42,
subject to intervening releases); its exact crates.io pin must then be updated.
