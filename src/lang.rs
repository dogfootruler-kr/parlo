use whatlang::{Detector, Lang, Script};

/// (code, English name for the model prompt, DeepL target code)
pub const LANGS: &[(&str, &str, &str)] = &[
    ("en", "English", "EN-US"),
    ("fr", "French", "FR"),
    ("ko", "Korean", "KO"),
    ("ja", "Japanese", "JA"),
    ("zh", "Chinese", "ZH-HANS"),
    ("es", "Spanish", "ES"),
    ("de", "German", "DE"),
    ("it", "Italian", "IT"),
    ("pt", "Portuguese", "PT-BR"),
    ("nl", "Dutch", "NL"),
    ("pl", "Polish", "PL"),
    ("ru", "Russian", "RU"),
    ("uk", "Ukrainian", "UK"),
    ("tr", "Turkish", "TR"),
    ("ar", "Arabic", "AR"),
    ("vi", "Vietnamese", "VI"),
    ("th", "Thai", "TH"),
    ("id", "Indonesian", "ID"),
];

pub fn name(code: &str) -> &'static str {
    LANGS.iter().find(|l| l.0 == code).map_or("English", |l| l.1)
}

pub fn deepl(code: &str) -> &'static str {
    LANGS.iter().find(|l| l.0 == code).map_or("EN-US", |l| l.2)
}

fn to_lang(code: &str) -> Option<Lang> {
    Some(match code {
        "en" => Lang::Eng,
        "fr" => Lang::Fra,
        "es" => Lang::Spa,
        "de" => Lang::Deu,
        "it" => Lang::Ita,
        "pt" => Lang::Por,
        "nl" => Lang::Nld,
        "pl" => Lang::Pol,
        "tr" => Lang::Tur,
        "vi" => Lang::Vie,
        "id" => Lang::Ind,
        _ => return None,
    })
}

/// Detects the source language. Any Hangul or kana decides it outright, because
/// Korean and Japanese messages are often mixed with Latin words and names.
/// Latin text is matched against the user's own languages, which keeps short
/// phrases from being mistaken for unrelated ones.
pub fn detect(text: &str, mine: &[String]) -> String {
    let count = |f: fn(char) -> bool| text.chars().filter(|c| f(*c)).count();
    let letters = count(char::is_alphabetic).max(1);
    let hangul = count(|c| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{AC00}'..='\u{D7AF}'));
    let kana = count(|c| matches!(c, '\u{3040}'..='\u{30FF}'));
    if hangul * 5 >= letters {
        return "ko".into();
    }
    if kana * 10 >= letters {
        return "ja".into();
    }
    let full = Detector::new().detect(text);
    if let Some(i) = &full
        && i.script() != Script::Latin
    {
        let code = match i.lang() {
            Lang::Cmn => "zh",
            Lang::Rus => "ru",
            Lang::Ukr => "uk",
            Lang::Ara => "ar",
            Lang::Tha => "th",
            Lang::Kor => "ko",
            Lang::Jpn => "ja",
            // Short Russian is easily taken for a neighbouring language.
            _ if i.script() == Script::Cyrillic && !i.is_reliable() => "ru",
            _ => "other",
        };
        return code.into();
    }
    let latin: Vec<Lang> = mine.iter().filter_map(|c| to_lang(c)).collect();
    let code_of = |l: Lang| LANGS.iter().find(|x| to_lang(x.0) == Some(l)).map(|x| x.0.to_string());
    if let Some(i) = &full
        && i.is_reliable()
        && letters > 40
        && let Some(c) = code_of(i.lang())
    {
        return c;
    }
    if latin.is_empty() {
        return full.and_then(|i| code_of(i.lang())).unwrap_or_else(|| "en".into());
    }
    Detector::with_allowlist(latin)
        .detect(text)
        .and_then(|i| code_of(i.lang()))
        .unwrap_or_else(|| "en".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_everyday_text() {
        let mine: Vec<String> = ["en", "fr", "ko"].map(String::from).to_vec();
        for (t, l) in [
            ("내일 세 시에 어린이집 앞에서 봐요~", "ko"),
            ("PR 리뷰 부탁드려요", "ko"),
            ("Salut ! T'es dispo ce soir ?", "fr"),
            ("Where is the meeting tomorrow?", "en"),
            ("Je voudrais réserver une table pour deux personnes demain soir.", "fr"),
            ("The deployment failed because the database URL was missing.", "en"),
            ("明日の会議は何時ですか", "ja"),
            ("今天天气很好", "zh"),
            ("Завтра в три часа у входа", "ru"),
        ] {
            assert_eq!(detect(t, &mine), l, "{t}");
        }
    }
}
