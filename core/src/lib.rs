//! What the Idleview screen shows, as pure functions.
//!
//! No network, no files, no clock reads: every function takes "now" as an argument.
//! That keeps the tests deterministic, and lets code running somewhere other than the
//! screen (the photo Worker runs in UTC) pass in the screen's local time.

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike};

pub mod i18n;
#[cfg(target_arch = "wasm32")]
mod wasm;
pub use i18n::Labels;
use i18n::{Language, Precipitation, Sky};
use serde::{Deserialize, Serialize};

// ===== Inputs =====

/// Current conditions, always metric, as Open-Meteo reports them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Weather {
    pub temperature_c: f64,
    pub humidity: f64,
    pub wind_kmh: f64,
    pub cloudcover: f64,
    pub rain_mm: f64,
    pub showers_mm: f64,
    pub snowfall_cm: f64,
    pub weathercode: i32,
    /// Local time at the location (Open-Meteo's `timezone=auto`).
    pub sunrise: Option<NaiveDateTime>,
    pub sunset: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Photo {
    pub url: String,
    pub author: String,
    pub author_url: String,
}

/// Unit choices. Strings rather than enums so a settings file holding a value this build
/// does not know still loads; `validate` then snaps it to a default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Units {
    pub temperature_unit: String, // "celsius" | "fahrenheit"
    pub time_format: String,      // "24h" | "12h"
    pub date_format: String,      // "dmy" | "mdy" | "ymd"
    pub wind_speed_unit: String,  // "kmh" | "mph" | "ms"
    /// The screen's language, one of `i18n::LANGUAGES`.
    pub language: String,
}

impl Default for Units {
    fn default() -> Self {
        Self {
            temperature_unit: "celsius".into(),
            time_format: "24h".into(),
            date_format: "dmy".into(),
            wind_speed_unit: "kmh".into(),
            language: "en".into(),
        }
    }
}

fn clamp_choice(value: &mut String, allowed: &[&str], fallback: &str) {
    let lowered = value.trim().to_lowercase();
    *value = if allowed.contains(&lowered.as_str()) {
        lowered
    } else {
        fallback.to_string()
    };
}

impl Units {
    pub fn validate(&mut self) {
        clamp_choice(
            &mut self.temperature_unit,
            &["celsius", "fahrenheit"],
            "celsius",
        );
        clamp_choice(&mut self.time_format, &["24h", "12h"], "24h");
        clamp_choice(&mut self.date_format, &["dmy", "mdy", "ymd"], "dmy");
        clamp_choice(&mut self.wind_speed_unit, &["kmh", "mph", "ms"], "kmh");
        clamp_choice(&mut self.language, &i18n::LANGUAGES, "en");
    }

    fn language(&self) -> Language {
        Language::from_code(&self.language)
    }

    fn is_12h(&self) -> bool {
        self.time_format == "12h"
    }
}

/// Which parts of the screen are shown. Missing fields default to shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Visibility {
    pub show_clock: bool,
    pub show_date: bool,
    pub show_weekday: bool,
    pub show_location: bool,
    pub show_temperature: bool,
    pub show_sunrise_sunset: bool,
    pub show_precipitation_cloudiness: bool,
    pub show_humidity_wind: bool,
}

impl Default for Visibility {
    fn default() -> Self {
        Self {
            show_clock: true,
            show_date: true,
            show_weekday: true,
            show_location: true,
            show_temperature: true,
            show_sunrise_sunset: true,
            show_precipitation_cloudiness: true,
            show_humidity_wind: true,
        }
    }
}

// ===== Photo search =====

/// Where the screen is, as far as the photo search cares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Region {
    /// South of the equator, where December is summer.
    pub southern: bool,
    /// Easter falls on the Orthodox date.
    pub orthodox: bool,
}

/// Countries (ISO 3166-1 alpha-2) whose Easter is the Orthodox one.
const ORTHODOX_EASTER: [&str; 14] = [
    "RO", "MD", "GR", "CY", "BG", "RS", "ME", "MK", "RU", "UA", "BY", "GE", "ET", "ER",
];

impl Region {
    /// Unknown latitude reads as northern, an unknown country as Western Easter.
    pub fn new(latitude: Option<f64>, country: Option<&str>) -> Self {
        Self {
            southern: latitude.is_some_and(|latitude| latitude < 0.0),
            orthodox: country.is_some_and(|country| {
                ORTHODOX_EASTER.contains(&country.trim().to_ascii_uppercase().as_str())
            }),
        }
    }
}

/// Meteorological seasons, turned around south of the equator.
pub fn season(month: u32, southern: bool) -> &'static str {
    let northern = match month {
        3..=5 => "spring",
        6..=8 => "summer",
        9..=11 => "autumn",
        _ => "winter",
    };
    if !southern {
        return northern;
    }
    match northern {
        "spring" => "autumn",
        "summer" => "winter",
        "autumn" => "spring",
        _ => "summer",
    }
}

/// Western (Gregorian) Easter Sunday: the anonymous Gregorian algorithm (Meeus).
pub fn western_easter(year: i32) -> NaiveDate {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    NaiveDate::from_ymd_opt(year, month as u32, day as u32).expect("Easter is a real date")
}

/// Orthodox Easter Sunday, in the Gregorian calendar: Meeus's Julian algorithm, then
/// the Julian-to-Gregorian offset (13 days from 1900 to 2099).
pub fn orthodox_easter(year: i32) -> NaiveDate {
    let a = year % 4;
    let b = year % 7;
    let c = year % 19;
    let d = (19 * c + 15) % 30;
    let e = (2 * a + 4 * b - d + 34) % 7;
    let month = (d + e + 114) / 31;
    let day = (d + e + 114) % 31 + 1;
    let julian =
        NaiveDate::from_ymd_opt(year, month as u32, day as u32).expect("Easter is a real date");
    // The gap grows by a day each century not divisible by 400: 13 days for 1900-2099.
    let offset = year / 100 - year / 400 - 2;
    julian + Duration::days(offset as i64)
}

pub fn holiday(date: NaiveDate, orthodox: bool) -> Option<&'static str> {
    let easter = if orthodox {
        orthodox_easter(date.year())
    } else {
        western_easter(date.year())
    };
    // Good Friday to Easter Monday.
    if date >= easter - Duration::days(2) && date <= easter + Duration::days(1) {
        return Some("easter");
    }
    match (date.month(), date.day()) {
        (12, 20..=26) => Some("christmas"),
        (12, 27..=31) | (1, 1..=5) => Some("new year"),
        (10, 25..=31) => Some("halloween"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeOfDay {
    Dawn,
    Day,
    Dusk,
    Night,
}

impl TimeOfDay {
    pub fn as_str(self) -> &'static str {
        match self {
            TimeOfDay::Dawn => "dawn",
            TimeOfDay::Day => "day",
            TimeOfDay::Dusk => "dusk",
            TimeOfDay::Night => "night",
        }
    }
}

/// Dawn and dusk are 30 minutes either side of sunrise and sunset. Without sun times
/// (weather unavailable) fall back to rough clock bands rather than assuming night.
pub fn time_of_day(
    now: NaiveDateTime,
    sunrise: Option<NaiveDateTime>,
    sunset: Option<NaiveDateTime>,
) -> TimeOfDay {
    if let (Some(sunrise), Some(sunset)) = (sunrise, sunset) {
        let half_hour = Duration::minutes(30);
        return if now < sunrise - half_hour || now > sunset + half_hour {
            TimeOfDay::Night
        } else if now <= sunrise + half_hour {
            TimeOfDay::Dawn
        } else if now >= sunset - half_hour {
            TimeOfDay::Dusk
        } else {
            TimeOfDay::Day
        };
    }

    match now.hour() {
        5..=7 => TimeOfDay::Dawn,
        8..=17 => TimeOfDay::Day,
        18..=20 => TimeOfDay::Dusk,
        _ => TimeOfDay::Night,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precip {
    None,
    Rain,
    Snow,
}

/// Coarse precipitation state. The weathercode catches rain or snow that has only just
/// started and has not yet accumulated a measurable amount.
pub fn precip(weather: &Weather) -> Precip {
    let code = weather.weathercode;
    if weather.snowfall_cm > 0.5 || matches!(code, 71..=77 | 85 | 86) {
        Precip::Snow
    } else if weather.rain_mm + weather.showers_mm > 0.5
        || matches!(code, 51..=67 | 80..=82 | 95..=99)
    {
        Precip::Rain
    } else {
        Precip::None
    }
}

/// The Unsplash search for right now. Night, dawn and dusk lead the query because they
/// are the most recognisable; during the day the season leads and weather qualifies it.
pub fn photo_query(
    now: NaiveDateTime,
    weather: Option<&Weather>,
    festive: bool,
    region: Region,
) -> String {
    if festive {
        if let Some(name) = holiday(now.date(), region.orthodox) {
            return name.to_string();
        }
    }

    let season = season(now.month(), region.southern);
    let tod = time_of_day(
        now,
        weather.and_then(|w| w.sunrise),
        weather.and_then(|w| w.sunset),
    );
    let precip = weather.map(precip).unwrap_or(Precip::None);
    let cloudy = weather.is_some_and(|w| w.cloudcover > 70.0) && season != "winter";

    match (tod, precip) {
        (TimeOfDay::Night, Precip::Snow) => format!("{season} snowy night"),
        (TimeOfDay::Night, Precip::Rain) => format!("{season} rainy night"),
        (TimeOfDay::Night, Precip::None) => format!("{season} night"),
        (TimeOfDay::Dawn, _) => format!("{season} dawn"),
        (TimeOfDay::Dusk, _) => format!("{season} dusk"),
        (TimeOfDay::Day, Precip::Snow) => format!("{season} snow"),
        (TimeOfDay::Day, Precip::Rain) => format!("{season} rain"),
        (TimeOfDay::Day, Precip::None) if cloudy => format!("{season} cloudy"),
        (TimeOfDay::Day, Precip::None) => season.to_string(),
    }
}

// ===== What the screen shows =====

/// Everything the renderer needs, already formatted. The renderer only places text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct View {
    pub time: String,
    /// "AM"/"PM" in 12-hour mode, drawn smaller beside the time.
    pub period: Option<String>,
    pub weekday: String,
    pub date: String,
    pub location: Option<String>,
    pub weather: Option<WeatherView>,
    pub photo: Option<Photo>,
    pub show: Visibility,
    /// The screen's language code, for the page's `lang` attribute.
    pub language: String,
    /// The screen's fixed words, in its language.
    pub labels: Labels,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WeatherView {
    pub temperature: String,
    pub sunrise: String,
    pub sunset: String,
    /// File name under `assets/`.
    pub precip_icon: String,
    pub precip_label: String,
    pub precip_value: String,
    /// One or two words for the weather now: what is falling, or else the sky.
    pub condition: String,
    pub humidity: String,
    pub wind: String,
    pub clouds: String,
}

pub fn view(
    now: NaiveDateTime,
    units: &Units,
    show: &Visibility,
    location: Option<&str>,
    weather: Option<&Weather>,
    photo: Option<&Photo>,
) -> View {
    let (time, period) = if units.is_12h() {
        (
            now.format("%-I:%M").to_string(),
            Some(now.format("%p").to_string()),
        )
    } else {
        (now.format("%H:%M").to_string(), None)
    };

    let language = units.language();
    let month = language.month(now.month0() as usize);
    let (day, year) = (now.day(), now.year());
    let date = match units.date_format.as_str() {
        "mdy" => format!("{month} {day:02}, {year}"),
        "ymd" => format!("{year} {month} {day:02}"),
        _ => format!("{} {month} {year}", language.day(day)),
    };

    View {
        time,
        period,
        weekday: language
            .weekday(now.weekday().num_days_from_monday() as usize)
            .to_string(),
        date,
        location: location.map(str::to_string),
        weather: weather.map(|w| weather_view(w, units)),
        photo: photo.cloned(),
        show: show.clone(),
        language: language.code().to_string(),
        labels: language.labels(),
    }
}

fn weather_view(weather: &Weather, units: &Units) -> WeatherView {
    let (temperature, temp_label) = match units.temperature_unit.as_str() {
        "fahrenheit" => (weather.temperature_c * 9.0 / 5.0 + 32.0, "°F"),
        _ => (weather.temperature_c, "°C"),
    };
    let (wind, wind_label) = match units.wind_speed_unit.as_str() {
        "mph" => (weather.wind_kmh * 0.621371, "mph"),
        "ms" => (weather.wind_kmh / 3.6, "m/s"),
        _ => (weather.wind_kmh, "km/h"),
    };
    let sun = |time: Option<NaiveDateTime>| match time {
        None => "--:--".to_string(),
        Some(t) if units.is_12h() => t.format("%-I:%M%P").to_string(),
        Some(t) => t.format("%H:%M").to_string(),
    };
    let (icon, label, value) = precipitation(weather, units.language());
    // Something falling names the weather ("Light Rain"); otherwise the sky does.
    let condition = if icon == "umbrella.svg" {
        units.language().sky(sky(weather)).to_string()
    } else {
        label.to_string()
    };

    WeatherView {
        temperature: format!("{} {}", whole(temperature), temp_label),
        sunrise: sun(weather.sunrise),
        sunset: sun(weather.sunset),
        precip_icon: icon.to_string(),
        precip_label: label.to_string(),
        precip_value: value,
        condition,
        humidity: format!("{}%", whole(weather.humidity)),
        wind: format!("{} {}", whole(wind), wind_label),
        clouds: format!("{}%", whole(weather.cloudcover)),
    }
}

/// The sky from the WMO weathercode, or from the cloud cover when the code says nothing
/// about it.
fn sky(weather: &Weather) -> Sky {
    match weather.weathercode {
        0 | 1 => Sky::Clear,
        2 => Sky::PartlyCloudy,
        3 | 45 | 48 => Sky::Overcast,
        _ if weather.cloudcover < 25.0 => Sky::Clear,
        _ if weather.cloudcover < 70.0 => Sky::PartlyCloudy,
        _ => Sky::Overcast,
    }
}

/// Rounded for display. Integer, so -0.4 °C reads "0 °C" rather than "-0 °C".
fn whole(value: f64) -> i64 {
    value.round() as i64
}

/// Icon, label and value for the precipitation tile, from the WMO weathercode.
fn precipitation(weather: &Weather, language: Language) -> (&'static str, &'static str, String) {
    use Precipitation as P;

    let liquid = weather.rain_mm + weather.showers_mm;
    let below = |unit: &str| format!("< {} {unit}", language.decimal(0.1));
    let rain = if liquid > 0.0 {
        format!("{} mm", language.decimal(liquid))
    } else {
        below("mm")
    };
    let snow = if weather.snowfall_cm > 0.0 {
        format!("{} cm", language.decimal(weather.snowfall_cm))
    } else {
        below("cm")
    };

    let (icon, word, value) = match weather.weathercode {
        95..=99 => ("droplets.svg", P::Thunder, rain),
        82 => ("droplets.svg", P::HeavyShower, rain),
        80 | 81 => ("droplets.svg", P::Shower, rain),
        85 | 86 => ("snowflake.svg", P::SnowShower, snow),
        56 | 57 | 66 | 67 => ("droplet.svg", P::Sleet, rain),
        65 => ("droplets.svg", P::HeavyRain, rain),
        63 => ("droplets.svg", P::Rain, rain),
        61 => ("droplet.svg", P::LightRain, rain),
        51 | 53 | 55 => ("droplet.svg", P::Drizzle, rain),
        75 => ("snowflake.svg", P::HeavySnow, snow),
        71 | 73 | 77 => ("snowflake.svg", P::Snow, snow),
        45 | 48 => (
            "cloud-fog.svg",
            P::Fog,
            language.precip(P::Active).to_string(),
        ),
        // Unknown code: trust the measurements if there are any, else call it clear.
        _ if weather.snowfall_cm > 0.0 => ("snowflake.svg", P::Snow, snow),
        _ if liquid > 0.0 => ("droplets.svg", P::Rain, rain),
        _ => (
            "umbrella.svg",
            P::Precip,
            language.precip(P::Clear).to_string(),
        ),
    };
    (icon, language.precip(word), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(month: u32, day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, month, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn weather() -> Weather {
        Weather {
            temperature_c: 18.2,
            humidity: 50.0,
            wind_kmh: 12.3,
            cloudcover: 0.0,
            rain_mm: 0.0,
            showers_mm: 0.0,
            snowfall_cm: 0.0,
            weathercode: 0,
            sunrise: Some(at(4, 26, 6, 13)),
            sunset: Some(at(4, 26, 20, 12)),
        }
    }

    #[test]
    fn renders_the_screenshot() {
        let view = view(
            at(4, 26, 10, 42),
            &Units {
                date_format: "mdy".into(),
                ..Units::default()
            },
            &Visibility::default(),
            Some("Bucharest"),
            Some(&weather()),
            None,
        );
        assert_eq!(view.time, "10:42");
        assert_eq!(view.period, None);
        assert_eq!(view.weekday, "Sunday");
        assert_eq!(view.date, "Apr 26, 2026");

        let w = view.weather.unwrap();
        assert_eq!(w.temperature, "18 °C");
        assert_eq!(w.sunrise, "06:13");
        assert_eq!(w.sunset, "20:12");
        assert_eq!(
            (w.precip_label.as_str(), w.precip_value.as_str()),
            ("Precip", "Clear")
        );
        assert_eq!(w.humidity, "50%");
        assert_eq!(w.wind, "12 km/h");
        assert_eq!(w.clouds, "0%");
    }

    #[test]
    fn twelve_hour_and_imperial_units() {
        let units = Units {
            temperature_unit: "fahrenheit".into(),
            time_format: "12h".into(),
            wind_speed_unit: "mph".into(),
            ..Units::default()
        };
        let view = view(
            at(4, 26, 15, 5),
            &units,
            &Visibility::default(),
            None,
            Some(&weather()),
            None,
        );
        assert_eq!(view.time, "3:05");
        assert_eq!(view.period.as_deref(), Some("PM"));
        assert_eq!(view.date, "26 Apr 2026");

        let w = view.weather.unwrap();
        assert_eq!(w.temperature, "65 °F");
        assert_eq!(w.wind, "8 mph");
        assert_eq!(w.sunrise, "6:13am");
        assert_eq!(w.sunset, "8:12pm");
    }

    #[test]
    fn unknown_units_snap_to_defaults() {
        let mut units = Units {
            temperature_unit: "Kelvin".into(),
            time_format: "12H".into(),
            ..Units::default()
        };
        units.validate();
        assert_eq!(units.temperature_unit, "celsius");
        assert_eq!(units.time_format, "12h");
    }

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn holidays_are_bounded() {
        let on = |month, day| holiday(date(2026, month, day), false);
        assert_eq!(on(12, 20), Some("christmas"));
        assert_eq!(on(12, 26), Some("christmas"));
        assert_eq!(on(12, 31), Some("new year"));
        assert_eq!(on(1, 5), Some("new year"));
        assert_eq!(on(10, 31), Some("halloween"));
        assert_eq!(on(12, 19), None);
        assert_eq!(on(1, 6), None);
        assert_eq!(on(10, 24), None);
    }

    #[test]
    fn easter_dates_match_the_calendars() {
        // Published dates, Western then Orthodox.
        for (year, western, orthodox) in [
            (2024, (3, 31), (5, 5)),
            (2025, (4, 20), (4, 20)),
            (2026, (4, 5), (4, 12)),
            (2027, (3, 28), (5, 2)),
            (2028, (4, 16), (4, 16)),
            (2030, (4, 21), (4, 28)),
        ] {
            assert_eq!(
                western_easter(year),
                date(year, western.0, western.1),
                "Western {year}"
            );
            assert_eq!(
                orthodox_easter(year),
                date(year, orthodox.0, orthodox.1),
                "Orthodox {year}"
            );
        }
    }

    #[test]
    fn easter_runs_from_good_friday_to_easter_monday_on_the_local_calendar() {
        // 2026: Western Easter is 5 April, Orthodox 12 April.
        assert_eq!(holiday(date(2026, 4, 2), false), None);
        assert_eq!(holiday(date(2026, 4, 3), false), Some("easter"));
        assert_eq!(holiday(date(2026, 4, 6), false), Some("easter"));
        assert_eq!(holiday(date(2026, 4, 7), false), None);

        assert_eq!(holiday(date(2026, 4, 5), true), None);
        assert_eq!(holiday(date(2026, 4, 10), true), Some("easter"));
        assert_eq!(holiday(date(2026, 4, 13), true), Some("easter"));
    }

    #[test]
    fn the_region_comes_from_latitude_and_country() {
        assert_eq!(
            Region::new(Some(44.4), Some("RO")),
            Region {
                southern: false,
                orthodox: true
            }
        );
        assert_eq!(
            Region::new(Some(-33.9), Some("au")),
            Region {
                southern: true,
                orthodox: false
            }
        );
        assert_eq!(Region::new(None, None), Region::default());
    }

    #[test]
    fn seasons_turn_around_south_of_the_equator() {
        assert_eq!(season(12, false), "winter");
        assert_eq!(season(12, true), "summer");
        assert_eq!(season(4, true), "autumn");
        assert_eq!(season(7, true), "winter");
        assert_eq!(season(10, true), "spring");

        let sydney = Region {
            southern: true,
            orthodox: false,
        };
        assert_eq!(photo_query(at(1, 15, 12, 0), None, true, sydney), "summer");
        // Christmas is Christmas in either hemisphere.
        assert_eq!(
            photo_query(at(12, 24, 12, 0), None, true, sydney),
            "christmas"
        );
    }

    #[test]
    fn the_screen_speaks_its_language() {
        let units = Units {
            language: "ro".into(),
            ..Units::default()
        };
        let mut w = weather();
        w.weathercode = 61;
        w.rain_mm = 1.25;
        let shown = view(
            at(4, 26, 10, 42),
            &units,
            &Visibility::default(),
            None,
            Some(&w),
            None,
        );
        assert_eq!(shown.weekday, "Duminică");
        assert_eq!(shown.date, "26 apr. 2026");
        assert_eq!(shown.labels.sunrise, "Răsărit");
        let w = shown.weather.unwrap();
        assert_eq!(
            (w.precip_label.as_str(), w.precip_value.as_str()),
            ("Ploaie slabă", "1,2 mm")
        );

        let units = Units {
            language: "de".into(),
            ..Units::default()
        };
        let shown = view_at(at(3, 2, 9, 0), &units);
        assert_eq!(
            (shown.weekday.as_str(), shown.date.as_str()),
            ("Montag", "02. März 2026")
        );

        let units = Units {
            language: "xx".into(),
            ..Units::default()
        };
        let mut checked = units.clone();
        checked.validate();
        assert_eq!(checked.language, "en");
        assert_eq!(view_at(at(3, 2, 9, 0), &units).weekday, "Monday");
    }

    fn view_at(now: NaiveDateTime, units: &Units) -> View {
        view(now, units, &Visibility::default(), None, None, None)
    }

    #[test]
    fn time_of_day_uses_sun_times_then_the_clock() {
        let (rise, set) = (Some(at(4, 26, 6, 0)), Some(at(4, 26, 20, 0)));
        assert_eq!(time_of_day(at(4, 26, 5, 20), rise, set), TimeOfDay::Night);
        assert_eq!(time_of_day(at(4, 26, 6, 20), rise, set), TimeOfDay::Dawn);
        assert_eq!(time_of_day(at(4, 26, 12, 0), rise, set), TimeOfDay::Day);
        assert_eq!(time_of_day(at(4, 26, 19, 45), rise, set), TimeOfDay::Dusk);
        assert_eq!(time_of_day(at(4, 26, 21, 0), rise, set), TimeOfDay::Night);

        // No sun times: not always night.
        assert_eq!(time_of_day(at(4, 26, 12, 0), None, None), TimeOfDay::Day);
        assert_eq!(time_of_day(at(4, 26, 23, 0), None, None), TimeOfDay::Night);
    }

    #[test]
    fn photo_queries() {
        let north = Region::default();
        let mut w = weather();
        assert_eq!(
            photo_query(at(4, 26, 12, 0), Some(&w), true, north),
            "spring"
        );
        assert_eq!(
            photo_query(at(4, 26, 23, 0), Some(&w), true, north),
            "spring night"
        );

        w.weathercode = 61; // just started raining, nothing measured yet
        assert_eq!(
            photo_query(at(4, 26, 12, 0), Some(&w), true, north),
            "spring rain"
        );
        assert_eq!(
            photo_query(at(4, 26, 23, 0), Some(&w), true, north),
            "spring rainy night"
        );

        w.weathercode = 0;
        w.cloudcover = 90.0;
        assert_eq!(
            photo_query(at(4, 26, 12, 0), Some(&w), true, north),
            "spring cloudy"
        );

        // No weather yet still gives a sensible search.
        assert_eq!(photo_query(at(7, 1, 12, 0), None, true, north), "summer");

        assert_eq!(
            photo_query(at(12, 24, 12, 0), None, true, north),
            "christmas"
        );
        assert_eq!(photo_query(at(12, 24, 12, 0), None, false, north), "winter");
    }

    #[test]
    fn condition_names_what_falls_or_else_the_sky() {
        let units = Units {
            language: "ro".into(),
            ..Units::default()
        };
        let mut w = weather();
        w.weathercode = 0;
        assert_eq!(weather_view(&w, &units).condition, "Senin");
        w.weathercode = 2;
        assert_eq!(weather_view(&w, &units).condition, "Parțial noros");
        w.weathercode = 61;
        assert_eq!(weather_view(&w, &units).condition, "Ploaie slabă");
        w.weathercode = 99;
        w.cloudcover = 90.0;
        w.rain_mm = 0.0;
        assert_eq!(weather_view(&w, &Units::default()).condition, "Thunder");
    }

    #[test]
    fn precipitation_tile_follows_the_weathercode() {
        let mut w = weather();
        w.weathercode = 95;
        w.rain_mm = 3.0;
        assert_eq!(
            precipitation(&w, Language::En),
            ("droplets.svg", "Thunder", "3.0 mm".to_string())
        );

        let mut w = weather();
        w.weathercode = 75;
        w.snowfall_cm = 5.0;
        assert_eq!(
            precipitation(&w, Language::En),
            ("snowflake.svg", "Heavy Snow", "5.0 cm".to_string())
        );

        let mut w = weather();
        w.weathercode = 45;
        assert_eq!(precipitation(&w, Language::En).1, "Fog");

        // Unknown code but measurable snow still reports snow.
        let mut w = weather();
        w.weathercode = 3;
        w.snowfall_cm = 2.0;
        assert_eq!(
            precipitation(&w, Language::En),
            ("snowflake.svg", "Snow", "2.0 cm".to_string())
        );
    }

    #[test]
    fn slightly_below_zero_is_not_negative_zero() {
        let mut w = weather();
        w.temperature_c = -0.4;
        let view = view(
            at(1, 10, 12, 0),
            &Units::default(),
            &Visibility::default(),
            None,
            Some(&w),
            None,
        );
        assert_eq!(view.weather.unwrap().temperature, "0 °C");
    }

    /// The photo Worker only accepts searches on its list (proxy/src/queries.json), which
    /// is what stops anyone spending the Unsplash quota on arbitrary searches. This fails
    /// if `photo_query` can produce a search the Worker would reject, or the list keeps
    /// one nothing produces any more.
    #[test]
    fn the_worker_allowlist_is_exactly_what_photo_query_produces() {
        use std::collections::BTreeSet;

        let allowlist: BTreeSet<String> =
            serde_json::from_str(include_str!("../../proxy/src/queries.json")).unwrap();

        let mut conditions: Vec<Option<Weather>> = vec![None];
        for (code, cloudcover) in [(0, 0.0), (0, 90.0), (61, 0.0), (71, 0.0)] {
            let mut w = weather();
            w.sunrise = None; // the clock bands cover dawn, day, dusk and night
            w.sunset = None;
            w.weathercode = code;
            w.cloudcover = cloudcover;
            conditions.push(Some(w));
        }

        let regions = [
            Region::default(),
            Region {
                southern: true,
                orthodox: false,
            },
            Region {
                southern: false,
                orthodox: true,
            },
            Region {
                southern: true,
                orthodox: true,
            },
        ];

        let mut produced = BTreeSet::new();
        let mut day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        while day.year() == 2026 {
            for hour in [3, 6, 12, 19] {
                let now = day.and_hms_opt(hour, 0, 0).unwrap();
                for w in &conditions {
                    for festive in [true, false] {
                        for region in regions {
                            produced.insert(photo_query(now, w.as_ref(), festive, region));
                        }
                    }
                }
            }
            day = day.succ_opt().unwrap();
        }

        assert_eq!(produced, allowlist);
    }

    #[test]
    fn missing_sun_times_render_as_dashes() {
        let mut w = weather();
        w.sunrise = None;
        let view = view(
            at(4, 26, 12, 0),
            &Units::default(),
            &Visibility::default(),
            None,
            Some(&w),
            None,
        );
        assert_eq!(view.weather.unwrap().sunrise, "--:--");
    }
}
