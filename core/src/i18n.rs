//! The words on the screen, in each language the screen speaks.
//!
//! Only what the screen shows is here. The tables are plain arrays, so a missing
//! translation is a compile error rather than an English word slipping through.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    En,
    Ro,
    De,
    Fr,
    Es,
}

/// The codes `Units::language` accepts, in the order the control panel lists them.
pub const LANGUAGES: [&str; 5] = ["en", "ro", "de", "fr", "es"];

impl Language {
    /// An unknown code reads as English; `Units::validate` snaps it there anyway.
    pub fn from_code(code: &str) -> Self {
        match code {
            "ro" => Language::Ro,
            "de" => Language::De,
            "fr" => Language::Fr,
            "es" => Language::Es,
            _ => Language::En,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::Ro => "ro",
            Language::De => "de",
            Language::Fr => "fr",
            Language::Es => "es",
        }
    }

    /// The first language in an HTTP `Accept-Language` header that the screen speaks,
    /// e.g. "ro-RO,ro;q=0.9,en;q=0.8" -> "ro". Weights are honoured.
    pub fn from_accept_language(header: &str) -> &'static str {
        let mut tags: Vec<(f32, &str)> = header
            .split(',')
            .filter_map(|part| {
                let mut pieces = part.trim().split(';');
                let tag = pieces.next()?.trim();
                let weight = pieces
                    .find_map(|p| p.trim().strip_prefix("q="))
                    .and_then(|q| q.parse::<f32>().ok())
                    .unwrap_or(1.0);
                (!tag.is_empty() && weight > 0.0).then_some((weight, tag))
            })
            .collect();
        // Stable, so equal weights keep the header's order.
        tags.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        tags.iter()
            .filter_map(|(_, tag)| {
                let primary = tag.split('-').next()?.to_ascii_lowercase();
                LANGUAGES.iter().copied().find(|code| *code == primary)
            })
            .next()
            .unwrap_or("en")
    }

    /// Monday first, as chrono's `num_days_from_monday`.
    pub fn weekday(self, index: usize) -> &'static str {
        const EN: [&str; 7] = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        const RO: [&str; 7] = [
            "Luni",
            "Marți",
            "Miercuri",
            "Joi",
            "Vineri",
            "Sâmbătă",
            "Duminică",
        ];
        const DE: [&str; 7] = [
            "Montag",
            "Dienstag",
            "Mittwoch",
            "Donnerstag",
            "Freitag",
            "Samstag",
            "Sonntag",
        ];
        const FR: [&str; 7] = [
            "Lundi", "Mardi", "Mercredi", "Jeudi", "Vendredi", "Samedi", "Dimanche",
        ];
        const ES: [&str; 7] = [
            "Lunes",
            "Martes",
            "Miércoles",
            "Jueves",
            "Viernes",
            "Sábado",
            "Domingo",
        ];
        self.pick(&EN, &RO, &DE, &FR, &ES)[index]
    }

    /// Abbreviated month, January = 0, as each language abbreviates it in a date.
    pub fn month(self, index: usize) -> &'static str {
        const EN: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        const RO: [&str; 12] = [
            "ian.", "feb.", "mar.", "apr.", "mai", "iun.", "iul.", "aug.", "sept.", "oct.", "nov.",
            "dec.",
        ];
        const DE: [&str; 12] = [
            "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.",
            "Dez.",
        ];
        const FR: [&str; 12] = [
            "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.",
            "nov.", "déc.",
        ];
        const ES: [&str; 12] = [
            "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
        ];
        self.pick(&EN, &RO, &DE, &FR, &ES)[index]
    }

    /// The day of the month as it stands before a month name: German writes "26. Apr.".
    pub fn day(self, day: u32) -> String {
        match self {
            Language::De => format!("{day:02}."),
            _ => format!("{day:02}"),
        }
    }

    /// A decimal number with one digit after the separator: "3.0" or "3,0".
    pub fn decimal(self, value: f64) -> String {
        let text = format!("{value:.1}");
        match self {
            Language::En => text,
            _ => text.replace('.', ","),
        }
    }

    pub fn precip(self, word: Precipitation) -> &'static str {
        let index = word as usize;
        const EN: [&str; 15] = [
            "Thunder",
            "Heavy Shower",
            "Shower",
            "Snow Shower",
            "Sleet",
            "Heavy Rain",
            "Rain",
            "Light Rain",
            "Drizzle",
            "Heavy Snow",
            "Snow",
            "Fog",
            "Precip",
            "Active",
            "Clear",
        ];
        const RO: [&str; 15] = [
            "Furtună",
            "Aversă puternică",
            "Aversă",
            "Aversă de ninsoare",
            "Lapoviță",
            "Ploaie torențială",
            "Ploaie",
            "Ploaie slabă",
            "Burniță",
            "Ninsoare abundentă",
            "Ninsoare",
            "Ceață",
            "Precipitații",
            "Prezentă",
            "Fără",
        ];
        const DE: [&str; 15] = [
            "Gewitter",
            "Starker Schauer",
            "Schauer",
            "Schneeschauer",
            "Schneeregen",
            "Starkregen",
            "Regen",
            "Leichter Regen",
            "Nieselregen",
            "Starker Schneefall",
            "Schnee",
            "Nebel",
            "Niederschlag",
            "Vorhanden",
            "Keiner",
        ];
        const FR: [&str; 15] = [
            "Orage",
            "Forte averse",
            "Averse",
            "Averse de neige",
            "Neige fondue",
            "Forte pluie",
            "Pluie",
            "Pluie faible",
            "Bruine",
            "Forte neige",
            "Neige",
            "Brouillard",
            "Précip.",
            "Présent",
            "Aucune",
        ];
        const ES: [&str; 15] = [
            "Tormenta",
            "Chubasco fuerte",
            "Chubasco",
            "Chubasco de nieve",
            "Aguanieve",
            "Lluvia fuerte",
            "Lluvia",
            "Lluvia ligera",
            "Llovizna",
            "Nevada fuerte",
            "Nieve",
            "Niebla",
            "Precip.",
            "Presente",
            "Ninguna",
        ];
        self.pick(&EN, &RO, &DE, &FR, &ES)[index]
    }

    /// The state of the sky when nothing is falling, for the weather sentence.
    pub fn sky(self, sky: Sky) -> &'static str {
        let index = sky as usize;
        const EN: [&str; 3] = ["Clear", "Partly cloudy", "Overcast"];
        const RO: [&str; 3] = ["Senin", "Parțial noros", "Înnorat"];
        const DE: [&str; 3] = ["Klar", "Teilweise bewölkt", "Bedeckt"];
        const FR: [&str; 3] = ["Dégagé", "Partiellement nuageux", "Couvert"];
        const ES: [&str; 3] = ["Despejado", "Parcialmente nublado", "Nublado"];
        self.pick(&EN, &RO, &DE, &FR, &ES)[index]
    }

    /// The fixed words around the figures.
    pub fn labels(self) -> Labels {
        let [current_weather, sunrise, sunset, humidity, wind, clouds, precipitation, locating, photo_by, on] =
            self.pick(
                &[
                    "Current Weather",
                    "Sunrise",
                    "Sunset",
                    "Humidity",
                    "Wind",
                    "Clouds",
                    "Precip",
                    "Locating…",
                    "Photo by",
                    "on",
                ],
                &[
                    "Vremea acum",
                    "Răsărit",
                    "Apus",
                    "Umiditate",
                    "Vânt",
                    "Nori",
                    "Precipitații",
                    "Se localizează…",
                    "Fotografie de",
                    "pe",
                ],
                &[
                    "Aktuelles Wetter",
                    "Sonnenaufgang",
                    "Sonnenuntergang",
                    "Luftfeuchte",
                    "Wind",
                    "Wolken",
                    "Niederschlag",
                    "Standort wird ermittelt…",
                    "Foto von",
                    "auf",
                ],
                &[
                    "Météo actuelle",
                    "Lever",
                    "Coucher",
                    "Humidité",
                    "Vent",
                    "Nuages",
                    "Précip.",
                    "Localisation…",
                    "Photo de",
                    "sur",
                ],
                &[
                    "Tiempo actual",
                    "Amanecer",
                    "Atardecer",
                    "Humedad",
                    "Viento",
                    "Nubes",
                    "Precip.",
                    "Localizando…",
                    "Foto de",
                    "en",
                ],
            )
            .map(str::to_string);
        let [pairing_title, pairing_or_type, pairing_hint, pairing_unavailable, pairing_port_hint] = self
            .pick(
                &[
                    "Scan to control this screen",
                    "Or type the token",
                    "T to show or hide · R for a new token (unpairs every device)",
                    "The control panel is unavailable",
                    "Close whatever else uses port {port}, then restart Idleview",
                ],
                &[
                    "Scanează ca să controlezi ecranul",
                    "Sau scrie codul",
                    "T arată sau ascunde · R pentru un cod nou (deconectează toate dispozitivele)",
                    "Panoul de control nu e disponibil",
                    "Închide programul care folosește portul {port}, apoi repornește Idleview",
                ],
                &[
                    "Scannen, um diesen Bildschirm zu steuern",
                    "Oder Code eingeben",
                    "T zeigt oder verbirgt · R für einen neuen Code (entkoppelt alle Geräte)",
                    "Die Steuerung ist nicht verfügbar",
                    "Beende, was Port {port} belegt, und starte Idleview neu",
                ],
                &[
                    "Scannez pour piloter cet écran",
                    "Ou saisissez le code",
                    "T pour afficher ou masquer · R pour un nouveau code (dissocie tous les appareils)",
                    "Le panneau de contrôle est indisponible",
                    "Fermez ce qui utilise le port {port}, puis relancez Idleview",
                ],
                &[
                    "Escanea para controlar esta pantalla",
                    "O escribe el código",
                    "T para mostrar u ocultar · R para un código nuevo (desvincula todos los dispositivos)",
                    "El panel de control no está disponible",
                    "Cierra lo que use el puerto {port} y reinicia Idleview",
                ],
            )
            .map(str::to_string);
        Labels {
            current_weather,
            sunrise,
            sunset,
            humidity,
            wind,
            clouds,
            precipitation,
            locating,
            photo_by,
            on,
            pairing_title,
            pairing_or_type,
            pairing_hint,
            pairing_unavailable,
            pairing_port_hint,
        }
    }

    fn pick<T: ?Sized>(
        self,
        en: &'static T,
        ro: &'static T,
        de: &'static T,
        fr: &'static T,
        es: &'static T,
    ) -> &'static T {
        match self {
            Language::En => en,
            Language::Ro => ro,
            Language::De => de,
            Language::Fr => fr,
            Language::Es => es,
        }
    }
}

/// The sky's words, in the order of the tables in `Language::sky`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sky {
    Clear,
    PartlyCloudy,
    Overcast,
}

/// The precipitation tile's words, in the order of the tables in `Language::precip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precipitation {
    Thunder,
    HeavyShower,
    Shower,
    SnowShower,
    Sleet,
    HeavyRain,
    Rain,
    LightRain,
    Drizzle,
    HeavySnow,
    Snow,
    Fog,
    Precip,
    Active,
    Clear,
}

/// The screen's fixed words, sent with every view so the page holds no text of its own.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Labels {
    pub current_weather: String,
    pub sunrise: String,
    pub sunset: String,
    pub humidity: String,
    pub wind: String,
    pub clouds: String,
    /// The precipitation tile's heading.
    pub precipitation: String,
    /// Shown in place of the location until it is known.
    pub locating: String,
    /// The photo credit reads "<photo_by> <author> <on> Unsplash".
    pub photo_by: String,
    pub on: String,
    /// The desktop screen's pairing card.
    pub pairing_title: String,
    pub pairing_or_type: String,
    pub pairing_hint: String,
    pub pairing_unavailable: String,
    /// Holds `{port}`, which the screen fills in.
    pub pairing_port_hint: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_language_is_matched_on_its_primary_tag_by_weight() {
        assert_eq!(
            Language::from_accept_language("ro-RO,ro;q=0.9,en-US;q=0.8,en;q=0.7"),
            "ro"
        );
        assert_eq!(Language::from_accept_language("ja,de;q=0.5,en;q=0.4"), "de");
        assert_eq!(Language::from_accept_language("en;q=0.2,fr;q=0.9"), "fr");
        assert_eq!(Language::from_accept_language("ES"), "es");
        assert_eq!(Language::from_accept_language("ja, zh"), "en");
        assert_eq!(Language::from_accept_language("ro;q=0,de"), "de");
        assert_eq!(Language::from_accept_language(""), "en");
    }

    #[test]
    fn every_language_has_every_word() {
        for code in LANGUAGES {
            let language = Language::from_code(code);
            for index in 0..7 {
                assert!(!language.weekday(index).is_empty());
            }
            for index in 0..12 {
                assert!(!language.month(index).is_empty());
            }
            assert!(!language.precip(Precipitation::Clear).is_empty());
            let labels = language.labels();
            assert!(!labels.locating.is_empty());
            assert!(labels.pairing_port_hint.contains("{port}"), "{code}");
            assert_eq!(language.code(), code);
        }
    }

    #[test]
    fn precipitation_words_line_up_with_their_tables() {
        assert_eq!(Language::En.precip(Precipitation::Thunder), "Thunder");
        assert_eq!(Language::En.precip(Precipitation::Fog), "Fog");
        assert_eq!(Language::En.precip(Precipitation::Clear), "Clear");
        assert_eq!(Language::Ro.precip(Precipitation::Clear), "Fără");
    }
}
