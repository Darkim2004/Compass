# `compass-ui` on Linux

What differs from [the launcher on Windows](compass-ui.md) (issue #225). The
page, the search, the ranking, the settings and their editor are the same code;
what they ask of the desktop is behind `crate::platform`, here `src/linux/`.
What the user decided is in
[decisions.md](decisions.md#the-launcher-on-linux).

GNOME is the desktop this is written for and tested on (Ubuntu 24.04, GNOME 46,
Wayland). In an X11 session the launcher takes its hotkey itself; on the other
Wayland desktops it asks the desktop for one, and where that is not possible
`compass-ui --toggle` can be given to a shortcut made by hand. It was also
tried in GNOME's X11 session, on KDE Plasma 5.27 and on Plasma 6.7, the last
one in a window of another desktop.

## Building

The window needs GTK 3 and WebKitGTK 4.1, so on Linux it is behind the cargo
feature `launcher`, off by default: the workspace builds and tests without
them, and `main.rs` then says how to build it and exits with 1. `build.rs` sets
`cfg(window)` on Windows, and on Linux with the feature; whatever needs Tauri
is `cfg(window)`, and only what needs one system names it.

A program with the page inside also needs `custom-protocol`, as `tauri build`
adds it: without it, a build loads the page from Vite.

## One launcher per session

`instance.rs`. The launcher owns the name `dev.compass.launcher` on the session
bus and answers `org.freedesktop.Application` at `/dev/compass/launcher`, which
is what a desktop entry with `DBusActivatable` and `gapplication` speak:
`Activate` shows the bar, the actions `toggle` and `quit` do what they say. The
object is served before the name is asked for, so no call finds the name
without it.

A second copy finds the name taken, passes its command on (`--toggle`,
`--quit`, or to show the bar) and exits; `--hidden` alone passes nothing on.
Exit code 1 says that the running copy did not answer in 5 s, or that there is
no session bus.

A command that comes before the page can draw waits in the inbox, also one that
comes before the launcher has read its own arguments. The page says
it is ready (`page_ready`), which also writes "window: the page is ready" to
the log. Of two commands that wait, leaving wins, and anything else shows the
bar.

`quit.rs`: quitting saves the settings first, for at most 5 s. When they cannot
be saved a notification says so and the launcher keeps running; a second quit
leaves, unless a save succeeded in between. The hotkey's copy in the file does
not keep it from quitting: the next start takes it from GNOME.

The package brings the desktop entry and a file that tells the session bus how to start
the launcher (`dev.compass.launcher.desktop` and `.service` in `packaging/linux`). The
menu, the hotkey of GNOME and `gapplication` therefore work also when it is not running:
the bus starts it with `--hidden`, and the call that follows shows the bar. The launcher's
libraries are only recommended by the package. Without them the entry is still in the menu,
and starting it does nothing.

## The tray icon

`tray.rs` (issue #311, [the decision](decisions.md#the-launcher-on-linux)). Where the desktop has a tray, which
is where somebody owns `org.kde.StatusNotifierWatcher` on the session bus, the launcher has an icon in it with
the click and the menu of Windows. The crate `ksni` speaks both protocols, StatusNotifierItem for the icon and
dbusmenu for its menu, on a bus connection of its own. Tauri's tray is not used: it needs the UI
thread, which would wait for the desktop, fails where there is no tray yet, and sends one size of icon.

- **A tray may come at any time.** The thread `compass-tray` asks to hear of the name's owner, then who it is,
  and waits until there is one; ksni starts only then, so a desktop without a tray has nothing but that
  thread. From there on ksni registers the icon with each new owner. It registers first and
  listens after, so an owner that took the name in between would never get the icon: `appear`
  compares the owner before and after, and begins again when it is another. On Plasma the owner is `kded6`,
  not the panel, which reads the icons again by itself when it restarts.
- **What it shows** is kept in one place (`Contents`): the hotkey, the history setting and the state of the
  update. Whoever changes one of them (the slot, the portal, Settings, `update.rs`) sets it there and wakes
  the thread, and never waits for the tray. It may be set before there is a tray.
- **The hotkey** is in the text of Show, as in the tooltip. dbusmenu can carry a shortcut, but GNOME's
  extension does not draw it, and the keys that a portal gives are text that is never parsed. Without a known
  hotkey nothing is said, unlike on Windows: the user may have a shortcut of their own for `--toggle`.
- **The menu's work** is that of the page and of the command line: `instance.rs` shows the bar and
  quits, and the rest runs on a worker. `Updates::choose` checks, installs or opens the release's page, and
  says what came of it in a notification; the labels and the notices are those of Windows (`crate::update`).
  A history that cannot be deleted is a notification too.
- **A click is a launch for GNOME's extension.** It sends a startup ID with every click, as the token of
  `ProvideXdgActivationToken`, and the pointer is busy over the top bar for 15 s unless somebody ends that launch:
  `end_launch` does. No test covers it. To check it on Ubuntu, wait 15 s after the last click, double-click the
  icon and leave the pointer on it: it must stay an arrow. A token that arrived only after its click would be
  missed; the extension sends it first.
- **The picture** is the dial that Windows shows. It has a dark face and a grey rim of its own, so it reads on a
  light and on a dark panel. It is sent in six sizes: Plasma draws it at 22 px and at 44 px at 200 %, GNOME's
  extension at 16 and 32.
- **Settings** say that Compass starts hidden in the tray only where it has the icon when they open
  (`Host::has_tray`).

## The hotkey

On Wayland no program can register a global hotkey by itself. On GNOME the
launcher keeps an entry of its own in the custom shortcuts of GNOME's settings
(`gnome.rs`): the path ends in `custom-keybindings/compass/`, and its command
is `gapplication action dev.compass.launcher toggle` when the session bus can
start this very program, else the program with `--toggle`. An entry whose
program is gone, or that goes through a session bus which can no longer start
Compass, is given the current one at the next start.

This is a *slot* (`settings/editor.rs`): one place outside the launcher that
holds the hotkey, which the user may also change there.

- **What the slot holds is in force**, whatever `ui-settings.json` says. The
  file follows it, at a start (`settle_start`, on the settings thread and before
  anything else reads the file) and whenever Settings open. A file with a
  problem is left for the user to correct, and gets the hotkey with the next
  save after that; so does one that could not be read at the start, whatever
  hotkey it turns out to have.
- The first start fills the slot, with the default or, when that is taken, the
  next candidate, and a notification says so. "First" is a file without the
  field `hotkey`; the field stays out of the file until the slot was filled, so
  that a start that could not fill it is tried again.
- An entry the user removed in GNOME's settings stays removed: the file gets an
  empty hotkey, and a notification says once that it no longer opens Compass.
  A settings file that came from another computer or desktop has a hotkey and
  no entry too, and that one is added. A mark tells the two apart (`was_added`):
  the name `Compass` at a second path among GNOME's custom shortcuts, one that is
  not in their list. It is in the same database as the entry, so the two are lost
  or copied together.
- A change in Settings, or in the file by hand, goes to the slot first. When
  the file cannot then be saved, the change stays in force and Settings say so;
  the editor remembers the hotkey the file still has (`stale_hotkey`), so that
  reading it again is not taken for a change made by hand, and saves at the
  next occasion. The same holds for a start that cannot save.
- An empty hotkey is none: in Settings, Delete removes it and Backspace
  restores the default.

An X11 session of another desktop is a slot too (`hotkeys.rs`, `Grabbed`): the
plugin used on Windows takes the keys from the X server. They are only lent
(`outlives_the_launcher` is false), so the file is what lasts: each start takes
what the file says, and when another program has that, the next candidate for
this session, with the file left as it is. A first start writes the hotkey that
was wanted, not the one that had to do (`Start::hotkey_to_save`). The plugin asks the server for events
every 50 ms, which is the most the bar can be late there. It calls back on a
thread of its own, so `on_hotkey` goes to the UI thread first.

### Assigned by the desktop

Wayland desktops other than GNOME are asked through the `GlobalShortcuts` portal
(`portal.rs`). There the desktop alone decides: the first time, KDE shows the
user the proposed keys, and it keeps both the keys and a refusal, so the next
starts are silent. A program can neither change the keys afterwards nor ask again.
Hence it is not a slot:

- `Host::desktop_hotkey` says what the desktop assigned (`DesktopHotkey`): keys,
  none, or that it cannot assign any. Settings show it on the hotkey's row,
  without the recorder, as it was when they opened. The keys are the
  desktop's own text, in the user's language, which is never parsed.
- The field `hotkey` of the settings file is neither read nor written, no
  hotkey is registered, and there is no notification about it.

One thread, `compass-portal`, owns a bus connection of its own and does everything
in order, reading its messages from before the first call: the portal answers a
call with a signal, which may come before the call returns. It needs no match
rule, since these signals are sent to the caller alone. No call has a time limit:
the answer to `BindShortcuts` waits for the user.

- `Registry.Register` tells the portal the launcher's desktop entry; without it, and
  with a portal older than 1.20, KDE cannot name the program that asks. A failure is
  only logged. The session's token is always the same because KDE then keeps the keys
  under it.
- After a refusal the thread goes on listening: the user can still give Compass keys
  in KDE's settings, which arrive with `ShortcutsChanged` and work at once.
- Any failure is `Unsupported`: usually no portal, or one without this interface. The
  thread has then ended, and only a shortcut made by hand works. Plasma 5
  is not asked at all: its portal never passes the request on, and opens the system's
  settings instead.

### Recording and key names

Before it takes a combination on GNOME, the launcher looks for it among GNOME's own
shortcuts: the custom ones, `media-keys`, the window manager's and the shell's
key bindings, and those of the shell's extensions. A combination in use is
refused with the name of the shortcut that has it. What GNOME takes for itself
while a hotkey is being recorded never reaches the launcher, so the field just
keeps waiting.

`accelerator.rs` translates between the way a hotkey is written in the settings
(`Super+Alt+Space`) and GTK's (`<Super><Alt>space`).

WebKitGTK does not tell the page that Super is held: neither `metaKey` nor
`getModifierState` says it. The window listens to GTK's key events, which come
before the page's, and sends `compass://super` when it changes;
`ui/src/platform.ts` keeps it and `keyPress.ts` adds it to every key.

GNOME gives a shortcut to the key that types its character by itself on the
keyboard in use, while the names of the browser's keys are those of a US
keyboard. So the window also sends what the pressed key types (`compass://types`,
for keys pressed with Ctrl, Alt or Super), and the page names digits and
punctuation by it (`hotkeyName`): on an Italian keyboard the key beside 0 is
`Quote`. A key whose character has no name here (`ò`, or `&` where digits need
Shift) is refused, and the row sends to the system's keyboard settings, which
can set it.

## The window

`window.rs`. The launcher asks GTK for X11, which on Wayland is XWayland: a
native Wayland window can neither choose its place nor stay above the others.
Where there is no X11 at all the log says that the desktop decides both.

- **Focus.** The window is presented with the X server's current time, also set
  as the window's user time: without it GNOME may treat the bar as something
  that opened by itself, and keep the keyboard from it. It is created able to
  take the focus, since GTK never gives it to a window that was not.
- **Losing it.** The bar closes when it loses the focus, but only a focus that
  this showing has had (`left_behind`): a window that is being shown may first
  hear that it has none.
- **Borrowed keys** (`focus.rs`). In an X11 session a key that some program has
  taken, the hotkey included, goes to that program while it is held, and GTK
  reports it to the bar as a loss of the focus. The X server knows whether the
  focus has moved, so it is asked before the bar closes. GTK then says nothing of
  a real loss that follows, and the server is asked again every 100 ms until the
  bar has the focus back or has lost it. The hotkey, which closes the bar only
  while it is in use, asks the server too. On Wayland a held key takes nothing away.
- **The monitor** is the one under the pointer. On Wayland an X11 program knows
  where the pointer is only while it is over an X11 window, so with several monitors
  KWin is asked instead (`kwin.rs`, `activeOutputName` on the session bus): it names the
  one where the pointer last moved, the screen was touched or a window was activated (Plasma 5
  has a setting for it). GDK gives the X server's monitors the same names. KWin is asked at
  each show, on a thread of its own that GTK's waits for, 100 ms at most. Without KWin, an
  answer or a monitor of that name it is the primary one.
- **Its size** is the page's, times the zoom that WebKitGTK gives the page
  (`page_zoom`): the DPI of the text, as GDK knows it, over 96. That is how Plasma
  has X11 programs scale themselves by a fraction, and how larger text is asked for
  elsewhere. GTK's own scale is whole and does not include it, so without the zoom the page
  was cut off at 160 %. It is read again at each show and each change of view.
- **It cannot be resized** (`config.resizable`), unlike on Windows: Tauri lets the edges
  of a resizable window without a frame be dragged. Such a window takes the size it
  requests, so its height is changed with `set_size_request`.
- **Its height** does not follow the view where there is a compositor: see
  [below](#the-height).
- **The work area** is what the bar is placed in. On Plasma's Wayland session only its
  height counts, and the width is the monitor's (`as_wide_as`). After a change of scale
  KWin 6.8 leaves in `_NET_WORKAREA` the new area measured with the old scale (2240x1358
  on a screen of 2560x1600, from 140 % to 160 %), which cannot be told from the area
  beside a panel: the bar was off centre.
- **Hovering** (`environment.rs`). Plasma on Fedora sets `GDK_CORE_DEVICE_EVENTS`, with
  which GDK knows of no pointer: WebKitGTK then answers no to `(hover: hover)`, and every hover
  style of the page is off. The launcher takes it out of its own environment before GTK
  starts, and gives it back to the programs it starts.
- **Corners and edge** are drawn by the page (the class `own-corners` on the
  root), and the window is transparent. So is [the shadow](#the-shadow).
- **The blur behind it**, where the desktop has one, is described [below](#the-blur-behind-the-bar).
- The launcher takes no drops. WebKit would open a file dropped on the page, so
  the webview is not a destination at all.

### The height

Growing an X window showed a part that nothing had drawn yet: black, or the blur without the
tint, and no motion (issue #305). In an X11 session and through XWayland, while the screen is
composited, the window therefore stays at its tallest (`placement_height`: the results or the
fatal screen) and only what is drawn and takes clicks changes. The rest is transparent.

- **The page** draws the visible part (`surface.ts`, `html.tall` in `theme.css`): it lays the
  content out once, at the taller of the two heights, and moves the edge in 150 ms with the
  curve of Windows' window, on animation frames; CSS could not tell Rust where the edge is.
  With reduced motion it takes one step.
- **Clicks** go through below it: the input shape (`cut_window`) is the visible part, never less
  than the bar. XWayland hands it to the compositor as the surface's input region, and window
  managers that frame the window copy it (openbox does). A bounding shape would not do: X keeps
  no pixels outside one, so growing it shows a part that is not drawn.
- **The blur and the input shape grow only with what the page has painted** (`surface.rs`): the
  page reports a height `PAINT_MS`, 100 ms, after it applied it (`surface_painted`), and a
  shrink is applied by Rust at once. Every change has a serial, so that a late report is dropped.
  A page that hangs leaves the blur too small, never where nothing is drawn. While something
  shrinks or grows its newest part is therefore tinted and not blurred.
- Nothing tells when a frame of the page reaches the screen. Counting two animation frames was not
  enough: KWin's blur came out up to 40 ms before the page.
- **Without a compositor**, where the rest of a taller window would not be transparent, and on a
  display that is not X11, the window has the height of the view and changes in one step. It
  switches when the compositor comes or goes, also while the bar is open.

### The shadow

No desktop draws one here (issue #306). Mutter gives none to an undecorated window with an
alpha channel, and KWin's (`_KDE_NET_WM_SHADOW`) would go around the whole window, which is taller
than the bar. So the page draws it (`html.tall::before` in `theme.css`), black in both themes, with
the height of the visible part and in the same frame. CSS leaves out what is under the bar
itself, which therefore stays as clear over a blur as it was.

- **Its room** is a transparent margin of the window: 32 px of the page (`SHADOW` in
  `surface.rs`), as far as the shadow reaches. The page is told where the bar begins (`side` and
  `top` of `Surface`), and the input shape and the blur begin there too (`shown_part`), so the
  shadow takes no clicks. Both are as wide as the page, which fills the width that the window
  really has: after a change of scale KWin gives an open window another one than it asked for, until
  the bar is opened again. There is a room only while the window stays at its tallest: without a
  compositor the margin would not be transparent, and there is no shadow.
- **It is cut to the work area** (`Room::around`). KWin and Mutter move a window that leaves the
  area, and the bar with it: with a margin of 40 px, a bar 10 px from the top edge came out 30 px
  too low on KWin and 62 on Mutter, below its panel. With the margin declared
  (`_GTK_FRAME_EXTENTS`) both take only the bar for the window, but then the versions of KWin
  disagree on the blur: 6.8.1 counts its region from the visible frame, as the source of 5.27 to
  6.4 does, and the source of the 6.8 branch and of master counts from the window. So it is not
  declared. A bar that does not fit the area has no shadow on that side.
- **The place of the bar** is what is kept, not the window's, when the compositor comes or goes and
  when the bar is back after an action that failed (`bar_place`, `put_bar_at`). At an opening the
  window is moved with Tauri's `set_position`, which waits in a queue until the bar is shown
  (`settle`): moved before that, a bar wider than openbox's work area opened at its edge.
- A picture of the window alone has the margin in it.

### The blur behind the bar

`blur.rs` (issue #302). The bar is opaque unless a blur is known to be in effect behind it,
since a translucent bar over sharp text is hard to read. KWin has the only blur that an X11
window can ask for, in an X11 session and through XWayland: the window property
`_KDE_NET_WM_BLUR_BEHIND_REGION`, which Better Blur DX reads too. The Wayland protocols for it
(`ext-background-effect-v1`, `org_kde_kwin_blur`) need a native Wayland surface.

- **Whether it is in effect.** KWin sets a property of the same name on the root window while
  the effect is loaded, and deletes it when it is not. The thread `compass-blur` has an X
  connection of its own and waits for that property to change; it asks for the events before
  its first look, so no change is lost between the two. The bar is translucent while the
  property is there and GDK says that windows are composited, as KDE's own library
  (`KWindowEffects`) has it. The desktop's name is not looked at. The answer goes to the page with
  `compass://appearance`, also while the bar is open: the effect can be switched off with a
  shortcut. When the X server cannot be asked the bar stays opaque, and the log says why.
- **The region** is the visible part without its round corners, in the X server's pixels: the
  page's 10 px (`CORNER_RADIUS`, the same number in `theme.css`) times its zoom and GTK's
  scale. It is set again whenever the size, the scale or the DPI changes and with each height
  the page reports; KWin clips it to the window. While nothing has been painted the property
  is removed, since KWin takes an empty region for the whole window. It is set also where
  nothing reads it, and an effect that is switched on later finds it.
- **Its rectangles lie one inside the other**, one for each row of pixels of the corners. KWin
  divides them by XWayland's scale, and up to 6.6 rounds each to whole units, as Better Blur DX
  does for such a KWin: strips side by side would leave gaps.
- **The tint** is 80 % of the solid surface (user decision), where Windows has 55 %: Acrylic
  brings a tint of its own and KWin's blur does not. The faintest text then has a contrast of 4.2 : 1
  over a white window in the dark theme and over a black one in the light theme, measured on
  KWin 6.8.4 (2.4 and 3.2 at 55 %, 6.2 and 5.0 on the opaque bar).

It was tried on KWin 6.8.4 at 100 % and 160 %, with its own blur and with Better Blur DX 2.6.

`ui_thread.rs` runs a closure on GTK's thread and waits for its answer. It has
5 s to begin: after that it is taken back and never runs, since its caller was
told that it failed. Once begun it is waited for. It attaches a source instead of using `MainContext::invoke`, which runs
the closure on the calling thread when no other holds the context.

## Memory while hidden

`memory.rs` (issue #309, [measured](../BENCHMARKS.md#the-hidden-launcher-on-linux-2026-12-29)). WebKit keeps what it
used to draw and run the page for as long as the page lives, and more with each use. It gives that back when memory is
short, and has no call to ask for it: a thread of its own, in the launcher's process, looks every 1 to 5 s at the
computer's memory and at that of the launcher's cgroup, and from 95 % of either tells its processes to drop their caches
and to collect garbage. So 10 s after the bar was hidden the launcher sets `memory.high` of its cgroup to 3 % over
what is in use, and takes it away 6 s later. Then it has glibc give back the free part of its own heap (`malloc_trim`).

- **Only in a unit of its own.** The cgroup must be of a unit made for the launcher, with its ID in the name, and every
  process in it must descend from it. In a terminal's or the session bus's, other programs would be limited too. The menu,
  the start at sign-in and `dbus-broker` each make such a unit.
- **The limit is taken away before the bar is shown**, in `bring_up`, through which it always comes. A hide begins the
  10 s again.
- **The limit is not felt.** The kernel holds back only what takes more memory while over the limit, and the hidden
  launcher does not. With 150 MB taken in the same cgroup on purpose the bar was still complete 50 ms after the call,
  instead of 18.
- **The file is written directly.** systemd's `SetUnitProperties` would keep the limit for the unit's name until the
  computer restarts, also for the next launcher if this one ended meanwhile. The cgroup goes with its unit.
- **Another limit is left alone**, one that was there and one set meanwhile. WebKit heeds it in the same way.
- **When it cannot be taken away** the bar is shown all the same, and the launcher tries again every 6 s. The log says so once.

What was tried and is not used: WebKit's cache model does nothing for a page that is loaded, and clearing its cache frees 4 MB.
`WebKitMemoryPressureSettings` are given when its context is made, which wry does without them, and compare a fixed
number with a size that WebKit's versions count differently. Having the kernel reclaim the memory
(`memory.reclaim`) swaps the page out, and the next show would wait for it.

## Opening

`actions.rs`. Files are handed to the application set for their type, never
run. That application may be one that runs them, as Wine and Java are, so the
type is looked at first, that of the target for a link (`handling`):

- a *program* is refused: executables and libraries, Windows programs,
  installers and shortcuts, Java archives, AppImages (`PROGRAM_TYPES`, and what
  the desktop's list of types derives from `application/x-executable` without
  being text);
- a *script* is opened as text: whatever is both executable and text in that
  list, which has shell, Python, JavaScript and others, and
  `RUNNABLE_TEXT_TYPES`. It goes to the application set for its type if that one
  also declares plain text, as an editor does, else to the one for plain text.
  `RUNNABLE_TEXT_TYPES` are looked at before the programs: in shared-mime-info 2.5
  `application/x-msdos-program` is another name of `application/x-bat` (issue #297), and
  a batch file would be refused;
- anything else goes to the application for its type. One that runs files of
  a type not listed here is a limit; so is one that declares plain text and runs
  it, and a file or a link's target replaced between the look and the moment the
  application reads it. The application gets the link's own path, not the
  target's, as on Windows.

The settings file goes to the application for plain text, because the one for JSON may be a
browser, and Ubuntu's cannot read a hidden folder. "Open folder" asks the file
manager to select the file (`org.freedesktop.FileManager1`) and, where none
answers in 2 s, opens the folder.

**The bar closes before the program starts** (`window::aside`), unlike on
Windows. GNOME brings a program to the front only if its start is not older
than the last thing the user did, and it counts the closing of the bar as such;
with the bar closed after the start, a program that was already running stayed
behind the others, with a notification that it "is ready". The start is 50 ms
after the closing (30 ms was enough on the test machine). The page hears of the
closing only when the program was started; when it was not, the bar is back
where it was, with the text and the reason.

A program is started from its desktop entry with GTK's launch context, which
carries the time. GLib reports what it can tell itself (no such entry, no such
folder, no terminal for a program that wants one), and what the session bus
answers for an application that it activates. That answer is waited for 5 s:
after that the application counts as started, since it may only be slow, and a
refusal that comes later goes to the log. A program that fails after its start
fails in silence, as it does from GNOME's own menu.

**An action ends only the showing it began in** (`Showing` in
`shell/window.rs`, a number that every show and hide changes, taken before
anything that may wait). The bar is closed or put back for an action, on GTK's thread, only
while that number is the same: the hotkey pressed while a slow file manager
answers opens a new bar, which the late answer leaves alone. The bar is
hidden directly, not through Tauri, whose own hide waits in a queue and took
away a bar shown right after it.

**Each program gets a systemd scope of its own** (`scope.rs`), as GNOME Shell
does. It would otherwise be in the launcher's unit, and end with the launcher
where systemd ends a unit as a whole: with `dbus-broker`, a program that the
session bus starts is in such a unit. A program without a process ID was
started by the bus, and has a unit already. Without systemd the log says that
the scope could not be made, and the program is left where it is.

## Dragging a result out

`drag.rs`. The page's gesture, the numbers of its presses and what they admit
are those of Windows (`crate::drag`). The drag itself is GTK's, begun and
answered on GTK's thread: only one at a time, and only if the button is still
down. Copy, move and link are offered. When a target asks for the file to be
deleted, nothing is.

- The bar stays open while the button is down, whatever takes the focus. After
  that it closes as usual, and always once a target has taken the file.
- Closing it while the button is down, with the hotkey or because a program is
  being started, cancels the drag (`abandon`): GTK would go on without the bar and still deliver. So does a
  button that came up before GTK was listening for it.
- A target may take the file and then fail to store it. GTK ends that drop like
  any other, and only `drag_drop_succeeded` tells it: the bar stays, and the item
  is not recorded as opened.
- GTK offers a file in two ways: as an address, and through the desktop's service
  that gives sandboxed programs access to it. That service carries only names
  that are text. With another name the target waits for it and never ends the
  drop, so such a file is offered as an address alone (`DragItem::is_text`).
- A target that never answers keeps the next drag waiting until GTK gives up on
  it, after 5 minutes. The page says so, and everything else works.

On Wayland GNOME keeps the keyboard for itself during a drag. So Escape does not
end it there, as with any program that runs through XWayland, and Shift does not
make it a move: the target copies. Letting go over the bar or the top panel, or
pressing the hotkey, ends it. In an X11 session Escape works.

KDE Plasma 5.27 on Wayland delivers the file, but tells a GTK program that runs
through XWayland neither that the button came up nor that the drop is done, until
the pointer is over one of its windows again. Until then the bar and the picture
of the file stay; the hotkey or `--toggle` closes both.

## Names and file systems of the disks

`drive_names.rs` (issue #307) answers for Index status, as on Windows: the service does not send them.

- **A mount point** has what the mount table says of it, and nothing on the disk is touched: the table, the nodes in
  `/dev` and udev's records are all in memory. So a disk that hangs keeps its name, and a network file system is not
  asked. The roots of the system service are all mount points. GLib reads the table. Of two mounts at one
  point the last counts, as a disk covers its automount; `g_unix_mount_at` would give the first. A mount that a later one
  on a folder above it hides is not told apart.
- **The label** is in udev's record of the block device, `/run/udev/data/b<major>:<minor>`, with `\xNN` for each byte that is
  not safe in a file name. The device is the mount's source, since btrfs has a number of its own in the table. The links
  in `/dev/disk/by-label` would do for most, but two disks that share a label have one link between them. The form of these records is
  not a documented interface: if it changed, or without udev, the labels would go and the paths stay.
- **The file system** is the kernel's name for it (`vfat`, `ntfs3`). A disk mounted through FUSE is `fuseblk` there,
  whatever is on it, so for that one udev's record is asked: `ntfs`, with ntfs-3g.
- **A folder** that is not a mount point has the file system of the nearest one above it, and no label
  ([the decision](decisions.md#the-launcher-on-linux)). That is right only if no link leads elsewhere, so one call asks the kernel to find the
  folder without following any (`openat2` with `RESOLVE_NO_SYMLINKS`). A folder behind a link, or that cannot be reached, is left
  out, and the page says "Unknown". So is one whose mount is not on a block device: a folder on NFS is not looked at, and with it go
  those on ZFS and on an overlay.

That call is the only one that can hang, and is `Bounded` to 1 s. While it does, every other *folder* says "Unknown" too;
mount points do not. A mount made between the reading of the table and the call is not guarded against: the call may
then reach it, and the file system told is that of before. The page asks again when it is next opened, or when the locations change.

## Pages of the desktop's settings

`settings_pages.rs` lists the desktop entries that open one page of GNOME's or
KDE's settings: hidden from the desktop's menu, meant for this desktop, and
starting its settings program with a page's name. One that is started through
D-Bus is left out: it would not be told the page. KDE's entries do not say
that they are KDE's, so the program looked for depends on `XDG_CURRENT_DESKTOP`.
They are found by their name and, as on Windows, by their hidden words (`Keywords`,
`X-KDE-Keywords` on Plasma 5, and [KDE's modules](#the-words-of-kdes-modules) on Plasma 6),
rank as pages of Windows' settings do, and are
opened by the entry's ID, which must be in the list. What that ID stands for when
the program is started must still be such a page (`is_page`), as an application
must still be one that the desktop shows. The list is read on a thread
of its own, and again when GLib says that the entries changed.

Neither GNOME nor KDE tells other programs the single settings of a page, or can open a page at
one (issue #308): their own searches know pages and hidden words.

### The words of KDE's modules

`kde_modules.rs`. KDE's words name the settings of a page ("tap to click", "variable refresh rate"),
in every language. Plasma 6 leaves them out of the desktop entries (none of 83 has any on 6.8.1),
and KRunner reads them from the page's module, a Qt plugin
`plasma/kcms/<kind>/<page>.so`. So does Compass, on Plasma, and adds them to those of the entry.

- **The note.** Qt 6 has a plugin's metadata in a note of the ELF file: the name `qt-project!`, the
  type `0x74510001`, four bytes of header and a map in CBOR, whose key 4 is the plugin's JSON
  (`QPluginMetaData` in Qt's `qplugin.h`). The crates `object` and `ciborium` read it. The library is
  data: nothing in it is loaded or run, and only its headers and notes are read. The 82 modules
  of the test machine took 5 ms, and their 1354 words add about 15 µs to a search.
- **The language** is the first of GLib's list that the plugin has, the order that GLib uses for the
  entry's own name. Where KDE has translated only one of the two, they differ.
- **The module** is the first of the command's arguments that names one in the plugin folders of
  Fedora, openSUSE, Debian, Ubuntu and Arch. An argument must be a plain file name, since any
  program can write a desktop entry. An option whose value is another module's name would give the
  page that one's words; no entry of Plasma 6.8 has an option before the page.
- **Without words in its module** a page is found by its name and what its entry has, and the log says
  nothing: 8 of the 83 have none. So it is with a Plasma installed elsewhere, and with a library
  that is not for 64 bits.
- A module replaced without a change of any entry keeps its old words until the next change or start.

## Applications and icons

`apps.rs` lists the desktop entries that the desktop would show
(`GAppInfo.should_show`), each known by the ID of its entry. The page's path
for one is `app:` and that ID. Its names are the entry's name, its generic name
and the name of its program, unless the program only runs another one (`sh`,
`flatpak`, `python3` and so on). The entry's file is dropped from the file
results, as a shortcut of the Start menu is on Windows. GLib leaves out an
entry whose program does not exist. The catalog is built again when GLib says
that the entries changed.

`icons.rs` finds the icon of an application or a settings page in GTK's icon theme
and draws it at the size asked for. An icon of one colour (GNOME's settings have
them) is drawn by GTK, on a thread of its own, in a grey that reads on both themes. Files and folders have the page's own icons: for the few types
whose icon Windows is asked for, the request is refused here, and the page keeps
its own.

## Updates

`update.rs` finds, downloads and installs a new version, and `package.rs` knows the package
managers ([the decisions](decisions.md#updates-on-linux), issue #310). Checks are as on Windows:
a minute after the start and daily for an installed copy, or when asked.

**Which copies.** A new version is installed only if the running program is
`/usr/bin/compass-ui`, `pkexec` is there, and `dpkg-query` or `rpm` knows an installed package
`compass`. This is asked at each check. Any other copy gets `Available`, whose button opens the
release's page.

**The feed** is `latest.json`, the same as on Windows, with the entries `linux-x86_64-deb` and
`linux-x86_64-rpm`. Launchers that do not know them ignore them. `tauri-plugin-updater` reads it,
downloads and checks the signature, which is bound to the version. Its own `install` is not used:
it runs `dpkg` or `rpm`, which resolve no dependencies, and without `pkexec` it asks for the
password itself.

**One thing at a time.** `UpdateStatus` is the state. A check begins only from `Idle`, `Ready` or
`Available`, an installation only from `Ready` with the version that the page showed, both under
one lock, and only what is under way changes the state. What was downloaded waits in
`~/.local/share/compass/updates`. A later start uses it if it still has the signature that the
feed names, and a check that finds nothing newer deletes it.

**Installing.** The file is read and verified again. The bar goes [aside](#the-window), since the
question for the password would open behind it, and comes back if nothing was installed. Then
`pkexec --disable-internal-agent` runs one of:

| Manager | Command | Why so |
| --- | --- | --- |
| `apt-get` | `install -y -o DPkg::Lock::Timeout=60` | Without the option it fails at once while another installation runs. |
| `dnf` | `upgrade -y` | `install` would put an older version over a newer one. |
| `zypper` | `--non-interactive install --allow-unsigned-rpm` | The packages are not signed for `rpm`; the launcher has checked them. |

- Each leaves a package alone that is newer than the file, also one that was installed while the
  question was open.
- A question that got no valid password is no error. `pkexec` ends with 126 when it was dismissed,
  but Plasma's ends as after wrong passwords, with 127 and "Not authorized". So does a system
  that forbids it and asks nothing, which is an error: `pkcheck` then tells the two apart.
- Any other exit code is not trusted: `zypper` has codes above 100 for a success, and 0 for a file
  that it left out. The installed version decides. For a failure, the last two lines of the output
  are the reason.
- The output goes to `~/.local/share/compass/logs/update.log`, a file and not a pipe, which
  would break under the package manager if the launcher ended.
- PackageKit was tried and is not used: on Fedora 45 it failed without a reason, and on Ubuntu
  it installs an older version.

**The new launcher.** The package's scripts restart the service. One that does not start, as with
a wrong `config.json`, does not fail the installation: it is stopped then, never the old one still
running, and the new bar says that the search is unavailable. The launcher saves the settings as
for a quit, gives its hotkey back to the X server, which would refuse it to the new one, and its
name on D-Bus, and calls `Activate` on that name. The bus starts the new program from its service
file, and the call has it open its bar. Only after the answer does the old one exit. If there is
none and the name is still free, the old one takes both back and goes on, with a notification; if
the name is taken, the new one was only slow. Install then starts the new version without
installing again. The launcher does not start the program itself, or replace itself with it: a
child belongs to the launcher's systemd unit and may end with it, and WebKit's processes would stay
as zombies of the new program.

## The other modules

- `autostart.rs` keeps `~/.config/autostart/dev.compass.launcher.desktop`, for
  a copy in `/usr/bin` or `/usr/local/bin` only. An entry that the desktop's
  own tool switched off stays off.
- `folders.rs`: the settings are in `~/.config/compass`, the data and the log in
  `~/.local/share/compass`, or below `XDG_CONFIG_HOME` and `XDG_DATA_HOME` when
  those are absolute paths.
- `watch.rs` follows the settings file, and acts when an editor is done writing.
- `region.rs` reads the decimal separator from the process's locale.

## Known limits

- An update replaces the launcher of the account that installs it. Those of other accounts that
  are signed in stay the old ones until they are quit.
- Between the last check of the downloaded file and the installation, a program of the same
  account could replace the file. Such a program could as well ask the same question itself, with
  the same `pkexec` and a file of its own. Handing over the checked bytes is no way out: `apt-get`
  takes only a path that ends in `.deb`.
- A sign-out in the seconds in which the package manager works can interrupt it. `apt` then says
  what to run.
- On a system whose `/usr` is an image, such as Fedora Silverblue, the installation should fail
  with the package manager's reason. This was not tried.
- When the portal ends or crashes, the hotkey it gave does nothing until Compass is
  quit and started again, or the user signs in again; Settings still show the keys.
- A program of KDE's that starts `kded6` on a desktop without a tray gives it a tray that nobody draws.
  Settings then name a tray that is not there.
- Trays of the old kind (XEmbed, as in i3bar) get no icon.
- A hotkey changed in GNOME's own settings is in the icon's menu once Compass's Settings were opened.
- A tray that does not answer while the icon is registered keeps the icon's menu waiting, not the launcher, and
  Settings may name a tray that shows no icon yet. When a tray refused the icon and another one replaces it
  directly, ksni registers the icon there without saying so: Settings then do not name the tray until it restarts.
- A tray that gives up its name and takes it back in the moment in which the icon is registered may lose it, until it
  restarts.
- Hyprland takes the keys from its own configuration and does not tell them, so
  Settings would show none although they work. It was not tried.
- Before portal 1.20, a launcher started in two ways (at sign-in, by hand) may be two
  programs to KDE, which then asks twice.
- A native Wayland desktop without XWayland decides where the bar opens and
  whether it gets the keyboard.
- With several monitors on Wayland the bar opens on the primary one, except on KDE Plasma: no
  other desktop is asked which one is in use (issue #291).
- A custom shortcut added in GNOME's settings in the very moment Compass adds or
  removes its own can be lost: GNOME keeps them in one list, with no lock.
- A shortcut removed in GNOME's settings comes back at the next start if the
  settings file could never be written, not even by the first start.
- A shortcut removed in GNOME's settings stays removed there, also when the
  settings file got another hotkey since, in an X11 session of another desktop;
  the file then loses that one too.
- A launcher that shares its cgroup gives nothing back while hidden: one started in a terminal, or by the session bus
  where that is `dbus-daemon`, as on Ubuntu, until the next sign-in. WebKit still does when the computer's memory is short.
- A file opened in a sandboxed application goes through the document portal, which
  GLib asks on GTK's thread: a portal that hangs holds the window.
- A scope is best effort: a program that ends or a launcher that quits in the
  same moment may miss it.
- On Plasma's Wayland session a panel at the side does not move the bar's centre. After a
  change of scale the bar may be a little higher or lower than it should, until KWin tells
  the work area again.
- At a fractional scale GNOME may draw an XWayland window slightly blurred.
- The bar is opaque on every desktop but KDE's: no other compositor is known to blur behind an
  XWayland window. One that blurs by its own rules, as picom can, does not say so.
- While every core is busy, a growing window may for a frame show the blur without the tint: the
  page's pixels were later than the 100 ms. It was seen once in two runs of twelve changes under
  that load, and not in three runs without it (KWin 6.8.4, headless, debug build).
- Without a compositor the height changes in one step.
- The taller window was tried with openbox and KWin, not with GNOME's Mutter.
- The shortcut stays in GNOME's settings when Compass is removed, since a
  package does not reach the users' settings; it then does nothing.
- The time from the hotkey to the painted bar was 39 ms (median of 15, 42 at
  worst) with a release build on the test machine, seen from the X server,
  before GNOME draws its own frame. No key typed right after the hotkey was lost
  in 8 tries.
