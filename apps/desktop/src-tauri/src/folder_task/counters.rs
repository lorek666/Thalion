use serde::{Serialize, Serializer, ser::SerializeMap};
use thalion_core::provider::Usage;

struct Count(u64);

impl Serialize for Count {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.0 < 1 << 53 {
            serializer.serialize_u64(self.0)
        } else {
            serializer.collect_str(&self.0)
        }
    }
}

pub(super) fn estimate<S: Serializer>(
    value: &Option<u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.map(Count).serialize(serializer)
}

pub(super) fn usage<S: Serializer>(value: &Usage, serializer: S) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(None)?;
    for (field, amount) in [
        ("input", value.input),
        ("cached_input", value.cached_input),
        ("cache_write_input", value.cache_write_input),
        ("output", value.output),
        ("reasoning_output", value.reasoning_output),
        ("total", value.total),
    ] {
        if let Some(amount) = amount {
            map.serialize_entry(field, &Count(amount))?;
        }
    }
    map.end()
}
