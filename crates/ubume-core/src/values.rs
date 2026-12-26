//! Small value helpers shared by every layer.

use ubume_json::{Object, Value};

/// The object behind `value`, when it is one; arrays and `null` are not.
pub fn as_record(value: &Value) -> Option<&Object> {
    value.as_object()
}

/// `index` limited to the valid positions of a list of `count` entries; zero for an empty
/// list.
pub fn clamp_index(index: i64, count: usize) -> usize {
    if count == 0 {
        0
    } else {
        usize::try_from(index.max(0))
            .unwrap_or(usize::MAX)
            .min(count - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_is_held_inside_the_list() {
        assert_eq!(clamp_index(5, 0), 0);
        assert_eq!(clamp_index(-3, 4), 0);
        assert_eq!(clamp_index(2, 4), 2);
        assert_eq!(clamp_index(9, 4), 3);
        assert_eq!(clamp_index(i64::MAX, 1), 0);
    }

    #[test]
    fn only_objects_are_records() {
        assert!(as_record(&ubume_json::json!({"a": 1})).is_some());
        assert!(as_record(&ubume_json::json!([1])).is_none());
        assert!(as_record(&Value::Null).is_none());
    }
}
