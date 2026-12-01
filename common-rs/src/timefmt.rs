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
