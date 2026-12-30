//! Style montażu AI: gotowe zestawy zasad i kolorów, które dostaje AI przy fragmencie.

use serde::{Deserialize, Serialize};

pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub sub: &'static str,
    /// Tło, główny, jasny, dodatek.
    pub colors: [[u8; 4]; 4],
    pub rules: &'static str,
}

pub const CUSTOM: &str = "wlasny";

/// Pierwszy styl jest domyślny.
pub const PRESETS: &[Preset] = &[
    Preset {
        id: "kinetyczny",
        name: "Kinetyczny",
        sub: "słowa w rytm głosu",
        colors: [[8, 6, 12, 255], [244, 81, 44, 255], [255, 246, 234, 255], [255, 197, 107, 255]],
        rules: "Typografia kinetyczna. Każde zdanie to osobna scena z jednym rysunkiem wynikającym ze słów. \
Słowa wskakują dokładnie wtedy, gdy są wypowiadane, z lekkim przeskokiem skali (ok. 0,4 s) i kilkoma iskrami, i wypełniają się kolorem od lewej do prawej. \
Jeszcze niewypowiedziane słowa są widoczne, ale przygaszone. W jednym zdaniu mieszaj kroje: ważne słowo wąskim grotem wersalikami, zwykłe szeryfem, spójniki kursywą. \
Litery lekko wygięte (łuk, fala), cały blok pochylony o 2-3 stopnie. Co kilka scen odwróć kolory (pełne tło w kolorze głównym). \
Przejścia ok. 0,34 s: koło, gwiazda, poziome paski, skos, rozsypanie liter. Postać dostaje jednolitą obwódkę i przesuniętą kolorową sylwetkę; tekst nie zasłania twarzy. Bez migania całym ekranem.",
    },
    Preset {
        id: "czysty",
        name: "Czysty",
        sub: "spokojny, firmowy",
        colors: [[15, 23, 42, 255], [59, 130, 246, 255], [248, 250, 252, 255], [148, 163, 184, 255]],
        rules: "Spokojna, czytelna grafika. Jeden krój bezszeryfowy w dwóch grubościach, dużo pustej przestrzeni, równe marginesy (8% szerokości). \
Elementy wjeżdżają miękko o 20-40 px z wyhamowaniem (0,4-0,6 s) i stoją nieruchomo, aż da się je przeczytać. Kolor główny tylko do wyróżnienia jednego elementu na raz. Żadnych wstrząsów, iskier ani obrotów.",
    },
    Preset {
        id: "shorts",
        name: "Shorts",
        sub: "szybki, na telefon",
        colors: [[0, 0, 0, 255], [255, 221, 0, 255], [255, 255, 255, 255], [255, 45, 85, 255]],
        rules: "Szybki montaż pod telefon. Obraz oryginalny zostaje, grafika jest nakładana (tryb nakładki na zielonym tle). \
Jedno do trzech słów na raz, bardzo grube wersaliki z czarnym obrysem, na środku kadru; góra i dół (po 12%) puste, bo zasłania je aplikacja. \
Zmiana co 0,8-1,5 s, wejścia sprężyste do 0,25 s, najważniejsze słowo w kolorze głównym. Strzałki, kółka i powiększenia tylko tam, gdzie coś pokazują.",
    },
    Preset {
        id: "kinowy",
        name: "Kinowy",
        sub: "powoli i nastrojowo",
        colors: [[10, 12, 16, 255], [201, 162, 95, 255], [240, 236, 228, 255], [92, 112, 128, 255]],
        rules: "Nastrój filmowy. Wąskie szeryfowe wersaliki z dużym odstępem między literami, małe w stosunku do kadru. \
Długie przenikania (0,8-1,5 s), bardzo powolny najazd (2-4% na ujęcie), delikatne ziarno i winieta. Jedna myśl na ujęcie, dużo ciemności. Żadnych sprężyn ani jaskrawych kolorów.",
    },
    Preset {
        id: "komiks",
        name: "Komiks",
        sub: "kadry i dymki",
        colors: [[255, 246, 214, 255], [230, 57, 70, 255], [20, 20, 30, 255], [69, 123, 157, 255]],
        rules: "Plansza komiksu. Kadry z grubą czarną ramką wjeżdżają po kolei, kropki rastra w tle, dymki z wypowiadanym tekstem, napisy dźwiękonaśladowcze tylko przy prawdziwym uderzeniu lub akcencie. \
Płaskie kolory bez gradientów, ruch skokowy (animacja co 2-3 klatki), linie szybkości przy przejściach.",
    },
    Preset {
        id: CUSTOM,
        name: "Własny",
        sub: "Twój opis stylu",
        colors: [[8, 6, 12, 255], [139, 92, 246, 255], [255, 255, 255, 255], [236, 72, 153, 255]],
        rules: "",
    },
];

pub fn preset(id: &str) -> &'static Preset {
    PRESETS.iter().find(|p| p.id == id).unwrap_or(&PRESETS[0])
}

/// Styl wybrany w projekcie: zestaw, kolory (można je zmienić) i własny opis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiStyle {
    pub id: String,
    pub colors: [[u8; 4]; 4],
    /// Dodatkowe zasady użytkownika (dla stylu „Własny” to cały opis).
    #[serde(default)]
    pub custom: String,
}

impl Default for AiStyle {
    fn default() -> Self {
        AiStyle::of(PRESETS[0].id)
    }
}

impl AiStyle {
    pub fn of(id: &str) -> Self {
        let p = preset(id);
        AiStyle { id: p.id.into(), colors: p.colors, custom: String::new() }
    }

    /// Styl dla fragmentu: własny fragmentu albo projektu.
    pub fn for_shot(&self, shot: Option<&str>) -> AiStyle {
        match shot {
            Some(id) if id != self.id => AiStyle { custom: self.custom.clone(), ..AiStyle::of(id) },
            _ => self.clone(),
        }
    }

    pub fn hex(&self) -> [String; 4] {
        self.colors.map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
    }

    pub fn rules(&self) -> String {
        let p = preset(&self.id);
        [p.rules, self.custom.trim()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\nDodatkowo od użytkownika: ")
    }
}
