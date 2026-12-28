use crate::season::{season, Season};
use crate::settings::ForcedTheme;
use chrono::NaiveDate;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Appearance {
    pub seq: u64,
    pub theme: Option<ForcedTheme>,
    pub backdrop: bool,
    pub season: Option<Season>,
}

#[derive(Debug)]
pub struct Look {
    current: Appearance,
    seasonal: bool,
    fixed_today: Option<NaiveDate>,
}

impl Look {
    pub fn new(
        theme: Option<ForcedTheme>,
        backdrop: bool,
        seasonal: bool,
        fixed_today: Option<NaiveDate>,
        today: NaiveDate,
    ) -> Self {
        let mut look = Self {
            current: Appearance {
                seq: 0,
                theme,
                backdrop,
                season: None,
            },
            seasonal,
            fixed_today,
        };
        look.current.season = look.season(today);
        look
    }

    pub fn current(&self) -> Appearance {
        self.current
    }

    pub fn set_theme(&mut self, theme: Option<ForcedTheme>) -> Option<Appearance> {
        self.publish(Appearance {
            theme,
            ..self.current
        })
    }

    // On Windows it does not change while the launcher runs.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn set_backdrop(&mut self, backdrop: bool) -> Option<Appearance> {
        self.publish(Appearance {
            backdrop,
            ..self.current
        })
    }

    pub fn set_seasonal(&mut self, on: bool, today: NaiveDate) -> Option<Appearance> {
        self.seasonal = on;
        self.refresh(today)
    }

    pub fn refresh(&mut self, today: NaiveDate) -> Option<Appearance> {
        self.publish(Appearance {
            season: self.season(today),
            ..self.current
        })
    }

    fn season(&self, today: NaiveDate) -> Option<Season> {
        if !self.seasonal {
            return None;
        }
        season(self.fixed_today.unwrap_or(today))
    }

    fn publish(&mut self, next: Appearance) -> Option<Appearance> {
        if next == self.current {
            return None;
        }
        self.current = Appearance {
            seq: self.current.seq + 1,
            ..next
        };
        Some(self.current)
    }
}

#[cfg(test)]
mod tests;
