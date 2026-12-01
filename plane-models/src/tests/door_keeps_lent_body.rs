//! SR5c: a body core lends past the `request` call (`plane::hold_body`) is kept by the door as it
//! is: the arrival's body is the lent memory, and the door makes no copy. A borrowed body is still
//! copied once, as before.

use crate::exchange::arrive::{arrive, arrive_kept, copy_count};

const BODY: &[u8] = br#"{"model":"m","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;

#[test]
fn a_lent_body_is_kept_with_no_door_copy() {
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let lent = bytes::Bytes::from(BODY.to_vec());
    copy_count::reset();
    let arrived = arrive_kept("POST", "/v1/chat/completions", caller, lent.clone(), &())
        .expect("the caller's request arrives");
    assert_eq!(
        copy_count::copies(),
        0,
        "the door copied a body core lent past the call"
    );
    assert_eq!(
        arrived.body.as_ptr(),
        lent.as_ptr(),
        "the arrival keeps the lent memory itself"
    );
    assert_eq!(arrived.model, "m");

    copy_count::reset();
    let borrowed = arrive("POST", "/v1/chat/completions", caller, BODY, &())
        .expect("the caller's request arrives");
    assert_eq!(copy_count::copies(), 1, "a borrowed body is copied once");
    assert_eq!(&borrowed.body[..], BODY);
}

/// The native interactions create keeps a body core lent past the call as it is, as the dialect
/// door does: no copy, the same memory. A borrowed body is still copied once.
#[test]
fn a_native_create_keeps_a_lent_body_with_no_copy() {
    let lent = bytes::Bytes::from(BODY.to_vec());
    copy_count::reset();
    let kept = crate::plane::native::kept_body(&lent, Some(lent.clone()));
    assert_eq!(
        copy_count::copies(),
        0,
        "the native create copied a body core lent past the call"
    );
    assert_eq!(
        kept.as_ptr(),
        lent.as_ptr(),
        "the create keeps the lent memory itself"
    );

    copy_count::reset();
    let copied = crate::plane::native::kept_body(BODY, None);
    assert_eq!(copy_count::copies(), 1, "a borrowed body is copied once");
    assert_eq!(&copied[..], BODY);
}
