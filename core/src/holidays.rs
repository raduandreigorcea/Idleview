//! The holidays and their photo searches, read from `data/holidays.json`. Adding one
//! means a line there, and its searches on the photo Worker's list
//! (proxy/src/queries.json; a test keeps the two the same).

use std::sync::OnceLock;

use chrono::{Datelike, Duration, NaiveDate};
use serde::Deserialize;

use crate::{orthodox_easter, western_easter};

#[derive(Debug, Deserialize)]
pub struct Holiday {
    #[serde(flatten)]
    when: When,
    /// The photo search by day, dawn and dusk included. Without one, the season and the
    /// weather pick the photo: "new year" by day finds mostly lettering and old years.
    #[serde(default)]
    pub day: Option<String>,
    /// The photo search once it is dark.
    pub night: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum When {
    /// (month, day), both included. May run over the new year.
    Dates { from: (u32, u32), to: (u32, u32) },
    /// First and last day, counted from Easter Sunday.
    Easter { easter: (i64, i64) },
}

impl When {
    fn includes(&self, date: NaiveDate, orthodox: bool) -> bool {
        match *self {
            When::Dates { from, to } => {
                let day = (date.month(), date.day());
                if from <= to {
                    from <= day && day <= to
                } else {
                    day >= from || day <= to
                }
            }
            When::Easter {
                easter: (first, last),
            } => {
                let sunday = if orthodox {
                    orthodox_easter(date.year())
                } else {
                    western_easter(date.year())
                };
                date >= sunday + Duration::days(first) && date <= sunday + Duration::days(last)
            }
        }
    }
}

/// The holiday on `date`; the first in the file wins where two overlap.
pub fn holiday(date: NaiveDate, orthodox: bool) -> Option<&'static Holiday> {
    static ALL: OnceLock<Vec<Holiday>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str(include_str!("../data/holidays.json"))
            .expect("holidays.json is checked by the tests")
    })
    .iter()
    .find(|h| h.when.includes(date, orthodox))
}
