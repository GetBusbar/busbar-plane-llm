// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::rewrite_frame_strip_usage;
use crate::codec::dialect::parse_sse_frame;

fn stripped(frame: &[u8]) -> Vec<u8> {
    let (_, payload) = parse_sse_frame(frame).unwrap();
    let mut out = Vec::new();
    rewrite_frame_strip_usage(&mut out, frame, &payload);
    out
}

#[test]
fn strip_changes_the_data_field_when_a_comment_repeats_the_payload() {
    let frame = concat!(
        ": {\"usage\":null,\"choices\":[{}]}\r\n",
        "data:{\"usage\":null,\"choices\":[{}]}\r\n\r\n",
    );
    let expected = concat!(
        ": {\"usage\":null,\"choices\":[{}]}\r\n",
        "data:{\"choices\":[{}]}\r\n\r\n",
    );
    assert_eq!(stripped(frame.as_bytes()), expected.as_bytes());
}

#[test]
fn strip_uses_the_following_comma_for_usage_at_the_start_of_multiline_data() {
    let frame = concat!(
        "data: {\"usage\":\n",
        "data: null,\n",
        "data: \"choices\":[{}]}\n\n",
    );
    let expected = "data: {\ndata: \ndata: \"choices\":[{}]}\n\n";
    assert_eq!(stripped(frame.as_bytes()), expected.as_bytes());
}
