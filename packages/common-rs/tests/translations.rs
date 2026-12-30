//! Compares translations with what i18next produced. `packages/dota` checks the same file.
//! Set `TRANSLATION_CASES` to compare against another set of cases.

use dotabod_common::i18n::I18n;
use serde_json::Value;

#[test]
fn matches_i18next() {
    let path = std::env::var("TRANSLATION_CASES")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/data/translations.json").into());
    let data: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let i18n = I18n::new(data["resources"].as_object().unwrap());
    let cases = data["cases"].as_array().unwrap();
    let wrong: Vec<_> = cases
        .iter()
        .filter_map(|case| {
            let (language, key) = (case["lng"].as_str().unwrap(), case["key"].as_str().unwrap());
            let actual = i18n.t(language, key, &case["options"]);
            (case["expected"] != actual.as_str()).then(|| {
                let (count, context) = (&case["options"]["count"], &case["options"]["context"]);
                let expected = &case["expected"];
                format!("{language} {key} count={count} context={context}\n  want {expected}\n  got  {actual:?}")
            })
        })
        .collect();
    let shown = wrong.iter().take(15).cloned().collect::<Vec<_>>().join("\n");
    assert!(wrong.is_empty(), "{} of {} differ:\n{shown}", wrong.len(), cases.len());
}
