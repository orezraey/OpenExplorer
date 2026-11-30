use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rune_i18n::Part;

use super::*;

fn catalog(id: &str) -> BTreeMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales").join("app").join(format!("{id}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn placeholders(message: &str) -> BTreeSet<&str> {
    rune_i18n::parts(message).filter_map(|part| if let Part::Arg(name) = part { Some(name) } else { None }).collect()
}

/// Every language uses only keys English has and only the placeholders of the English message
/// (a name the call doesn't pass would read as nothing). Portuguese has every message; another
/// language may still lack some, which then show in English.
#[test]
fn every_language_matches_english() {
    let en = catalog(ENGLISH);
    for info in locales().iter().skip(1) {
        let id = info.id();
        let lang = catalog(id);
        for (key, message) in &lang {
            // A plural form English lacks (`few`, `many`) reads `other`'s placeholders.
            let source = en.get(key).or_else(|| {
                let (base, _) = key.rsplit_once('.')?;
                PLURALS.contains(&base).then(|| en.get(&format!("{base}.other")))?
            });
            let source = source.unwrap_or_else(|| panic!("{id}.json: \"{key}\" isn't in en.json"));
            let extra: Vec<_> = placeholders(message).difference(&placeholders(source)).copied().collect();
            assert!(extra.is_empty(), "{id}.json: \"{key}\" uses {extra:?}, which the English message doesn't have");
        }
        let missing: Vec<&String> = en.keys().filter(|key| !lang.contains_key(*key)).collect();
        println!("{id}: {} of {} messages still in English", missing.len(), en.len());
        if id == PORTUGUESE {
            assert!(missing.is_empty(), "pt-BR.json lacks {missing:?}");
        }
    }
}

/// Automatic: a Portuguese system speaks Portuguese, Portugal's too; any other, English.
#[test]
fn systems_get_their_language() {
    let pick = |tags: &[&str]| locales()[I18N.negotiate(tags.iter().copied())].id();
    assert_eq!((pick(&["pt-PT"]), pick(&["pt-BR"]), pick(&["de-DE", "pt-BR"]), pick(&["de-DE", "en-US"]), pick(&["fr"]), pick(&[])), ("pt-BR", "pt-BR", "pt-BR", "en", "en", "en"));
}

#[test]
fn words_follow_the_language() {
    // Tests start in Portuguese.
    let name = "Fotos";
    assert_eq!((t!("common.cancel"), tn!("common.items", 1), tn!("common.items", 2)), ("Cancelar", "1 item".to_string(), "2 itens".to_string()));
    // CLDR puts 0 with 1 in Portuguese; the app writes it as a plural, as it always has.
    assert_eq!(tn!("common.items", 0), "0 itens");
    assert_eq!(tr!("common.renamed_to_name", name), "Renomeado para \"Fotos\".");
    assert_eq!((grouped(1_553_451_055), decimal("1.45 GB".into()), grouped(1234), grouped(999)), ("1.553.451.055".into(), "1,45 GB".into(), "1.234".into(), "999".into()));
    assert_eq!(text_in(ENGLISH, key!("common.cancel")), "Cancel");
    set_locale(ENGLISH);
    assert!(source());
    assert_eq!((t!("common.cancel"), tn!("common.items", 1), tn!("common.items", 2)), ("Cancel", "1 item".to_string(), "2 items".to_string()));
    assert_eq!((grouped(1_553_451_055), decimal("1.45 GB".into())), ("1,553,451,055".into(), "1.45 GB".into()));
    assert_eq!(tn!("common.items", 0), "0 items");
    assert!(!set_locale("xx"));
    set_locale(PORTUGUESE);
    assert_eq!(locale().id(), PORTUGUESE);
}
