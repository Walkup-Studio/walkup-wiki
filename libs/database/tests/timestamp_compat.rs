use chrono::{DateTime, LocalResult, TimeZone, Utc};
use chrono_tz::America::New_York;
use sqlx::{postgres::PgArgumentBuffer, Encode, Postgres};

#[test]
fn existing_json_and_postgres_timestamps_keep_their_precision() {
  // PostgreSQL encodes timestamptz in signed microseconds since 2000-01-01 UTC.
  // Include instants on both sides of the epoch to catch rounding or offset drift.
  for (stored, micros) in [
    ("1999-12-31T23:59:59.999999Z", -1_i64),
    ("2000-01-01T00:00:00Z", 0),
    ("2000-01-01T00:00:00.123456Z", 123456),
  ] {
    let json = format!("\"{stored}\"");
    let timestamp: DateTime<Utc> = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&timestamp).unwrap(), json);

    let mut buf = PgArgumentBuffer::default();
    let _ = <DateTime<Utc> as Encode<Postgres>>::encode_by_ref(&timestamp, &mut buf).unwrap();
    assert_eq!(buf.as_slice(), micros.to_be_bytes());
  }
}

#[test]
fn imported_offsets_keep_distinct_instants_across_daylight_saving_time() {
  let LocalResult::Ambiguous(early, late) = New_York.with_ymd_and_hms(2024, 11, 3, 1, 30, 0) else {
    panic!("expected the repeated hour in New York");
  };
  for (zoned, original) in [
    (early, "2024-11-03T01:30:00-04:00"),
    (late, "2024-11-03T01:30:00-05:00"),
  ] {
    let imported = DateTime::parse_from_rfc3339(original).unwrap();
    assert_eq!(zoned.with_timezone(&Utc), imported.with_timezone(&Utc));
  }
}
