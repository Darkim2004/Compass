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
pub fn is_on(bar: &ApplicationWindow) -> bool {
    let Some(own) = x11_window(bar) else {
        return false;
    };
    SERVER.with(|server| {
        let server = server.get_or_init(|| x11rb::connect(None).ok().map(|(server, _)| server));
        server
            .as_ref()
            .and_then(|server| holds_the_focus(server, own.xid() as u32))
            .unwrap_or(false)
    })
}

// GTK gives the focus to a window of its own inside the one that is seen.
fn holds_the_focus(server: &RustConnection, own: u32) -> Option<bool> {
    let focus = server.get_input_focus().ok()?.reply().ok()?.focus;
    if focus == own {
        return Some(true);
    }
    let parent = server.query_tree(focus).ok()?.reply().ok()?.parent;
    Some(parent == own)
}
