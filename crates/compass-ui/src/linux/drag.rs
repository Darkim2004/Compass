use tauri::async_runtime::Receiver;

// Until dragging is written for Linux.
#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Dropped,
    Kept,
    Failed(i32),
}

#[derive(Clone, Copy, Debug)]
pub struct Ticket;

pub struct DragItem;

impl Ticket {
    pub fn epoch(self) -> u64 {
        0
    }
}

pub fn draggable(_path: &str) -> bool {
    true
}

pub fn admit(_press: u64) -> Result<Option<Ticket>, String> {
    Ok(None)
}

pub fn cancel(_press: u64) {}

pub fn invalidate() {}

pub fn epoch() -> u64 {
    0
}

pub fn carrying() -> bool {
    false
}

pub fn start(_ticket: Ticket, _item: DragItem) -> Result<Option<Receiver<Outcome>>, String> {
    Ok(None)
}
