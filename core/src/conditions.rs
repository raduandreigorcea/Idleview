//! The weather's names, read from `data/conditions.json`: which weathercodes each covers,
//! whether rain or snow falls, and its words in every language. A new condition, or a
//! better translation, is a change to that file alone.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::i18n::Language;
use crate::{Precip, Weather};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub id: String,
    /// WMO weathercodes.
    codes: Vec<i32>,
    /// Names only the sky, so measured rain or snow overrules it.
    #[serde(default)]
    sky: bool,
    #[serde(default)]
    pub falls: Precip,
    /// By language code.
    words: HashMap<String, String>,
}

impl Condition {
    /// The name in `language`, or in English where it has none.
    pub fn word(&self, language: Language) -> &str {
        self.words
            .get(language.code())
            .or_else(|| self.words.get("en"))
            .map_or(&self.id, String::as_str)
    }
}

pub fn all() -> &'static [Condition] {
    static ALL: OnceLock<Vec<Condition>> = OnceLock::new();
    ALL.get_or_init(|| {
        serde_json::from_str(include_str!("../data/conditions.json"))
            .expect("conditions.json is checked by the tests")
    })
}

fn by_id(id: &str) -> &'static Condition {
    all()
        .iter()
        .find(|c| c.id == id)
        .expect("the fallback conditions are checked by the tests")
}

/// The condition the weathercode names. A code that names only the sky, or nothing we
/// know, gives way to measured snow or rain.
pub fn condition(weather: &Weather) -> &'static Condition {
    let named = all()
        .iter()
        .find(|c| c.codes.contains(&weather.weathercode));
    match named {
        Some(c) if !c.sky => c,
        _ if weather.snowfall_cm > 0.0 => by_id("snow"),
        _ if weather.rain_mm + weather.showers_mm > 0.0 => by_id("rain"),
        Some(c) => c,
        None if weather.cloudcover < 25.0 => by_id("clear"),
        None if weather.cloudcover < 70.0 => by_id("partly_cloudy"),
        None => by_id("overcast"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::LANGUAGES;

    #[test]
    fn every_condition_has_a_word_in_every_language_and_its_own_codes() {
        let mut codes = std::collections::HashSet::new();
        for c in all() {
            for code in LANGUAGES {
                assert!(
                    c.words.get(code).is_some_and(|w| !w.is_empty()),
                    "{} has no word in {code}",
                    c.id
                );
            }
            for code in &c.codes {
                assert!(codes.insert(*code), "two conditions claim code {code}");
            }
        }
    }

    #[test]
    fn the_fallback_conditions_exist() {
        for id in ["snow", "rain", "clear", "partly_cloudy", "overcast"] {
            assert_eq!(by_id(id).id, id);
        }
    }
}
