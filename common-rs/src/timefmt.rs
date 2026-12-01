use jiff::Timestamp;

/// Serializes `ts` in chrono's RFC 3339 form: `Z` and 0, 3, 6 or 9 fraction digits.
pub fn serialize_utc<S: serde::Serializer>(
    ts: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let nanos = ts.subsec_nanosecond().unsigned_abs();
    let precision = if nanos == 0 {
        0
    } else if nanos.is_multiple_of(1_000_000) {
        3
    } else if nanos.is_multiple_of(1_000) {
        6
    } else {
        9
    };
    serializer.collect_str(&format_args!("{ts:.precision$}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_chrono_bytes() {
        for (input, expected) in [
            ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05Z"),
            (
                "2026-01-02T03:04:05.000000001Z",
                "2026-01-02T03:04:05.000000001Z",
            ),
            ("2026-01-02T03:04:05.1Z", "2026-01-02T03:04:05.100Z"),
            ("2026-01-02T03:04:05.12Z", "2026-01-02T03:04:05.120Z"),
            ("2026-01-02T03:04:05.123Z", "2026-01-02T03:04:05.123Z"),
            ("2026-01-02T03:04:05.1234Z", "2026-01-02T03:04:05.123400Z"),
            ("2026-01-02T03:04:05.123456Z", "2026-01-02T03:04:05.123456Z"),
            (
                "2026-01-02T03:04:05.1234567Z",
                "2026-01-02T03:04:05.123456700Z",
            ),
            (
                "2026-01-02T03:04:05.123456789Z",
                "2026-01-02T03:04:05.123456789Z",
            ),
            (
                "2026-01-02T03:04:05.445340+00:00",
                "2026-01-02T03:04:05.445340Z",
            ),
            ("1969-12-31T23:59:58.5Z", "1969-12-31T23:59:58.500Z"),
            (
                "1969-12-31T23:59:59.999999999Z",
                "1969-12-31T23:59:59.999999999Z",
            ),
        ] {
            let ts: Timestamp = input.parse().unwrap();
            let written = serialize_utc(&ts, serde_json::value::Serializer).unwrap();
            assert_eq!(written, expected, "{input}");
            assert_eq!(expected.parse::<Timestamp>().unwrap(), ts, "{input}");
        }
    }
}
