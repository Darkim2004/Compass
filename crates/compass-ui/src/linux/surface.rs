use crate::layout::{Surface, BAR_HEIGHT};
use gtk::gdk::Rectangle;

// How far the shadow of theme.css reaches from the bar.
const SHADOW: f64 = 32.0;

// What the window holds around the bar for its shadow, in the page's pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Room {
    pub side: f64,
    pub top: f64,
    pub bottom: f64,
}

impl Room {
    const NONE: Self = Self {
        side: 0.0,
        top: 0.0,
        bottom: 0.0,
    };

    // No more than the work area has: a window that leaves it is moved by the window manager.
    pub fn around(bar: &Rectangle, area: &Rectangle, zoom: f64) -> Self {
        let most = (SHADOW * zoom).round() as i32;
        let taken = |free: i32| f64::from(free.clamp(0, most)) / zoom;
        let left = bar.x() - area.x();
        let right = area.x() + area.width() - bar.x() - bar.width();
        Self {
            side: taken(left.min(right)),
            top: taken(bar.y() - area.y()),
            bottom: taken(area.y() + area.height() - bar.y() - bar.height()),
        }
    }
}

// What the window holds, what the page was told to show and how much of it the page has painted.
// The blur and the clicks only grow with the last, so that neither is ever where nothing is drawn.
#[derive(Debug, Default)]
pub struct Cut {
    reserved: f64,
    room: Room,
    tall: bool,
    height: f64,
    painted: f64,
    serial: u32,
    sequence: u32,
}

impl Cut {
    pub const fn new() -> Self {
        Self {
            reserved: 0.0,
            room: Room::NONE,
            tall: false,
            height: 0.0,
            painted: 0.0,
            serial: 0,
            sequence: 0,
        }
    }

    pub fn reserve(&mut self, height: f64, room: Room) {
        self.reserved = height;
        self.room = room;
    }

    pub fn change(&mut self, tall: bool, height: f64, animate: bool) -> Surface {
        // A window that was as tall as the page had all of it drawn.
        if tall && !self.tall {
            self.painted = self.height;
        }
        self.tall = tall;
        self.height = height;
        self.painted = self.painted.min(height);
        self.serial = self.serial.wrapping_add(1);
        self.sequence = 0;
        self.surface(animate)
    }

    pub fn painted(&mut self, serial: u32, sequence: u32, height: f64) -> bool {
        if !self.tall || serial != self.serial || sequence <= self.sequence || !height.is_finite() {
            return false;
        }
        self.sequence = sequence;
        self.painted = height.clamp(0.0, self.height);
        true
    }

    pub fn surface(&self, animate: bool) -> Surface {
        let room = self.room();
        Surface {
            tall: self.tall,
            side: room.side,
            top: room.top,
            height: self.height,
            animate,
            serial: self.serial,
        }
    }

    pub fn is_tall(&self) -> bool {
        self.tall
    }

    // Without a compositor it would not be transparent.
    pub fn room(&self) -> Room {
        if self.tall {
            self.room
        } else {
            Room::NONE
        }
    }

    pub fn height(&self) -> f64 {
        self.height
    }

    pub fn window_height(&self) -> f64 {
        if self.tall {
            self.reserved.max(self.height)
        } else {
            self.height
        }
    }

    // None where the whole window is shown.
    pub fn blur_height(&self) -> Option<f64> {
        self.tall.then_some(self.painted)
    }

    // The bar takes its clicks also before the page has drawn it.
    pub fn input_height(&self) -> Option<f64> {
        self.tall.then_some(self.painted.max(BAR_HEIGHT))
    }
}

#[cfg(test)]
mod tests;
