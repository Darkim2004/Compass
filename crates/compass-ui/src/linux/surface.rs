use crate::layout::{Surface, BAR_HEIGHT};

// What the window holds, what the page was told to show and how much of it the page has painted.
// The blur and the clicks only grow with the last, so that neither is ever where nothing is drawn.
#[derive(Debug, Default)]
pub struct Cut {
    reserved: f64,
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
            tall: false,
            height: 0.0,
            painted: 0.0,
            serial: 0,
            sequence: 0,
        }
    }

    pub fn reserve(&mut self, height: f64) {
        self.reserved = height;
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
        Surface {
            tall: self.tall,
            height: self.height,
            animate,
            serial: self.serial,
        }
    }

    pub fn is_tall(&self) -> bool {
        self.tall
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
