use super::window::x11_window;
use gtk::ApplicationWindow;
use std::cell::OnceCell;
use x11rb::protocol::xproto::ConnectionExt;
use x11rb::rust_connection::RustConnection;

thread_local! {
    static SERVER: OnceCell<Option<RustConnection>> = const { OnceCell::new() };
}

// What the X server says, whoever has the keys for a moment. A key that any program has taken for
// itself goes to that program while it is held, and GTK reports it as a loss of the focus.
pub fn is_on(bar: &ApplicationWindow) -> Option<bool> {
    let own = x11_window(bar)?.xid() as u32;
    SERVER.with(|server| {
        let server = server.get_or_init(|| x11rb::connect(None).ok().map(|(server, _)| server));
        holds_the_focus(server.as_ref()?, own)
    })
}

// GTK gives the focus to a window of its own inside the one that is seen.
fn holds_the_focus(server: &RustConnection, own: u32) -> Option<bool> {
    let focus = server.get_input_focus().ok()?.reply().ok()?.focus;
    if focus == own || focus == x11rb::NONE {
        return Some(focus == own);
    }
    let parent = server.query_tree(focus).ok()?.reply().ok()?.parent;
    Some(parent == own)
}
