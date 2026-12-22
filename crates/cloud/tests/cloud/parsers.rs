//! The parsers of what a broker, a viewer or a console sends, with random input.

use cloud::fuzz;
use proptest::prelude::*;

/// Random bytes, and bytes that look right at first.
fn input() -> impl Strategy<Value = Vec<u8>> {
    let bytes = || proptest::collection::vec(any::<u8>(), 0..300);
    let front = proptest::sample::select(vec![0x20, 0x30, 0x90, 0xD0, 1, 2]);
    let small = 0..40u8;
    let shaped = (front, small, bytes()).prop_map(|(front, length, rest)| {
        let mut out = vec![front, length, 0, 0, 0, 0, 0, length];
        out.extend(rest);
        out
    });
    let json = r#"\{"(event|payload|answer|id|status)":("answer"|"icecandidate"|\{\}|[0-9]{1,9})(,"candidate":"(a=)?candidate:.{0,9}")?\}"#
        .prop_map(String::into_bytes);
    prop_oneof![bytes(), shaped, json]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]
    #[test]
    fn no_input_breaks_a_parser(bytes in input()) {
        fuzz::packets(&bytes);
        fuzz::blocks(&bytes);
        fuzz::signal(&bytes);
    }
}
