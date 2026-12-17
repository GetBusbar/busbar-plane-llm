//! The one-pass model splice answers every body exactly as the general member edit does.

use super::*;

fn general(body: &[u8], model: &[u8]) -> Option<Vec<u8>> {
    let mut edits: Vec<Edit<'_>> = DECLS
        .iter()
        .filter_map(|d| d.array_stream_shim_key)
        .map(Edit::Remove)
        .collect();
    edits.push(Edit::Set("model", Cow::Borrowed(model)));
    spans::apply_top(body, &edits)
}

#[test]
fn the_model_splice_matches_the_general_edit() {
    let shim = DECLS
        .iter()
        .find_map(|d| d.array_stream_shim_key)
        .expect("a dialect declares an array-stream shim key");
    let bodies: Vec<String> = vec![
        r#"{"model":"p","messages":[]}"#.into(),
        r#"{ "messages" : [ {"model":"inner"} ] , "model" : "p" }"#.into(),
        r#"{"model":"p","x":1,"model":"q"}"#.into(),
        r#"{"model":"gpt-4o","messages":[]}"#.into(),
        r#"{"model":"gpt-4o"}"#.into(),
        r#"{"model":null}"#.into(),
        r#"{"model":7,"model":"gpt-4o"}"#.into(),
        r#"{"messages":[]}"#.into(),
        r#"{}"#.into(),
        r#"{"model":"p"}"#.into(),
        format!(r#"{{"model":"p","{shim}":true}}"#),
        r#"{"model":"p","é":1}"#.into(),
        r#"{"model":"p","a":1,"model":"b","model":"c","model":"d","model":"e"}"#.into(),
        r#"[1,2]"#.into(),
        r#"{"model":"p""#.into(),
        r#"  {"model":"p"}  "#.into(),
    ];
    for model in [&br#""gpt-4o""#[..], br#""m\"q""#] {
        for body in &bodies {
            let general = general(body.as_bytes(), model);
            let fast = splice_model_only(body.as_bytes(), model, None);
            if let Some(fast) = fast {
                assert_eq!(fast, general, "{body}");
            }
        }
    }
    assert!(splice_model_only(br#"{"model":"p"}"#, br#""gpt-4o""#, None).is_some());
}
