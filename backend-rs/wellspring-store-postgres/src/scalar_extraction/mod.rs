mod nop_serializer;

use serde::{
    Serialize,
    ser::{SerializeMap, SerializeStruct, SerializeStructVariant},
};
use xxhash_rust::xxh3::Xxh3Default;

use crate::scalar_extraction::nop_serializer::NopSerializer;

/// Advisory-lock key extraction, the Rust equivalent of `StableHash` in DbEventStore.
///
/// The hash scheme diverges from the C# implementation (XXH3 over UTF-8 instead of SHA1
/// over UTF-16LE): advisory locks therefore never collide across writer implementations,
/// so only one writer implementation may be live against a database at a time.
pub fn extract_lock_keys<'a>(
    events: impl IntoIterator<Item = &'a dyn erased_serde::Serialize>,
) -> Vec<i64> {
    let mut keys = Vec::new();
    let mut hash = Xxh3Default::new();
    for event in events {
        event
            .serialize(LockKeySerializer {
                keys: &mut keys,
                hash: &mut hash,
            })
            .expect("key extraction cannot fail");
    }
    keys.sort_unstable();
    keys.dedup();

    keys
}

struct LockKeySerializer<'buf> {
    hash: &'buf mut Xxh3Default,
    keys: &'buf mut Vec<i64>,
}

#[derive(Debug)]
enum ExtractorErr {
    NotScalar,
    Custom(String),
}

impl core::fmt::Display for ExtractorErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotScalar => f.write_str("value is not a scalar"),
            Self::Custom(message) => f.write_str(message),
        }
    }
}
impl core::error::Error for ExtractorErr {}
impl serde::ser::Error for ExtractorErr {
    fn custom<T>(msg: T) -> Self
    where
        T: core::fmt::Display,
    {
        Self::Custom(msg.to_string())
    }
}

impl<'a> LockKeySerializer<'a> {
    fn descender(self) -> Result<DimDescender<'a>, ExtractorErr> {
        Ok(DimDescender {
            output: self.keys,
            hash: self.hash,
            entry_scalar: true,
        })
    }
}

#[allow(unused)]
impl<'buf> serde::Serializer for LockKeySerializer<'buf> {
    type Ok = ();
    type Error = ExtractorErr;

    type SerializeSeq = NopSerializer;
    type SerializeTuple = NopSerializer;
    type SerializeTupleStruct = NopSerializer;
    type SerializeTupleVariant = NopSerializer;
    type SerializeMap = DimDescender<'buf>;
    type SerializeStruct = DimDescender<'buf>;
    type SerializeStructVariant = DimDescender<'buf>;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_some<T>(self, value: &T) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + serde::Serialize,
    {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_unit_struct(self, name: &'static str) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }

    fn serialize_newtype_struct<T>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + serde::Serialize,
    {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + serde::Serialize,
    {
        value.serialize(self)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(NopSerializer)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(NopSerializer)
    }

    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Ok(NopSerializer)
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Ok(NopSerializer)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        self.descender()
    }

    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        self.descender()
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        self.descender()
    }
}

struct DimDescender<'a> {
    output: &'a mut Vec<i64>,
    hash: &'a mut Xxh3Default,
    entry_scalar: bool,
}

impl<'a> DimDescender<'a> {
    fn scalar_field<T>(&mut self, key: &[u8], value: &T) -> Result<(), ExtractorErr>
    where
        T: ?Sized + Serialize,
    {
        self.hash.reset();
        self.hash.update(key);
        self.hash.update(&[0x1f]); // ascii field separator.
        match value.serialize(ScalarHasher {
            hash: &mut *self.hash,
        }) {
            Ok(()) => self.output.push(self.hash.digest() as i64),
            Err(ExtractorErr::NotScalar) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

impl SerializeStruct for DimDescender<'_> {
    type Ok = ();

    type Error = ExtractorErr;

    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error>
    where
        T: ?Sized + Serialize,
    {
        self.scalar_field(key.as_bytes(), value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }
}

impl SerializeStructVariant for DimDescender<'_> {
    type Ok = ();

    type Error = ExtractorErr;

    fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error>
    where
        T: ?Sized + Serialize,
    {
        self.scalar_field(key.as_bytes(), value)
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }
}

impl SerializeMap for DimDescender<'_> {
    type Ok = ();

    type Error = ExtractorErr;

    fn serialize_key<T>(&mut self, key: &T) -> Result<(), Self::Error>
    where
        T: ?Sized + Serialize,
    {
        self.hash.reset();
        match key.serialize(ScalarHasher {
            hash: &mut *self.hash,
        }) {
            Ok(()) => {
                self.hash.update(&[0x1f]); // ascii field separator.
                self.entry_scalar = true;
            }
            Err(ExtractorErr::NotScalar) => {
                self.hash.reset();
                self.entry_scalar = false;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn serialize_value<T>(&mut self, value: &T) -> Result<(), Self::Error>
    where
        T: ?Sized + Serialize,
    {
        if !self.entry_scalar {
            return Ok(());
        }
        match value.serialize(ScalarHasher {
            hash: &mut *self.hash,
        }) {
            Ok(()) => self.output.push(self.hash.digest() as i64),
            Err(ExtractorErr::NotScalar) => self.hash.reset(),
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        Ok(())
    }
}

struct ScalarHasher<'a> {
    hash: &'a mut Xxh3Default,
}
impl ScalarHasher<'_> {
    fn update(self, data: &[u8]) -> Result<(), ExtractorErr> {
        self.hash.update(data);
        Ok(())
    }
}

#[allow(unused)]
impl<'a> serde::ser::Serializer for ScalarHasher<'a> {
    type Ok = ();

    type Error = ExtractorErr;

    type SerializeSeq = NopSerializer;

    type SerializeTuple = NopSerializer;

    type SerializeTupleStruct = NopSerializer;

    type SerializeTupleVariant = NopSerializer;

    type SerializeMap = NopSerializer;

    type SerializeStruct = NopSerializer;

    type SerializeStructVariant = NopSerializer;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        self.update(&[if v { 1 } else { 0 }])
    }

    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        self.update(&v.to_le_bytes())
    }

    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        let mut buf = [0; char::MAX_LEN_UTF8];
        self.serialize_str(v.encode_utf8(&mut buf))
    }

    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        self.update(v.as_bytes())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        self.update(v)
    }

    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_some<T>(self, value: &T) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_unit_struct(self, name: &'static str) -> Result<Self::Ok, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_newtype_struct<T>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + Serialize,
    {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error>
    where
        T: ?Sized + Serialize,
    {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        Err(ExtractorErr::NotScalar)
    }
}

#[cfg(test)]
mod tests {
    use serde::Serialize;

    use super::extract_lock_keys;

    #[derive(Serialize)]
    struct TwoScalars {
        auction_id: String,
        amount: i64,
    }

    #[derive(Serialize)]
    struct WithArray {
        auction_id: String,
        images: Vec<String>,
    }

    #[derive(Serialize)]
    struct WithNested {
        auction_id: String,
        nested: Nested,
    }

    #[derive(Serialize)]
    struct Nested {
        value: i64,
    }

    #[derive(Serialize)]
    struct WithOption {
        user_id: String,
        maybe: Option<i64>,
    }

    fn keys_for(event: &impl serde::Serialize) -> Vec<i64> {
        extract_lock_keys([&event as &dyn erased_serde::Serialize])
    }

    #[test]
    fn scalar_fields_yield_distinct_keys() {
        let keys = keys_for(&TwoScalars {
            auction_id: "a".into(),
            amount: 5,
        });
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
    }

    #[test]
    fn extraction_is_deterministic() {
        let first = keys_for(&TwoScalars {
            auction_id: "a".into(),
            amount: 5,
        });
        let second = keys_for(&TwoScalars {
            auction_id: "a".into(),
            amount: 5,
        });
        assert_eq!(first, second);
    }

    #[test]
    fn array_fields_yield_no_key() {
        let keys = keys_for(&WithArray {
            auction_id: "a".into(),
            images: vec!["x".into(), "y".into()],
        });
        assert_eq!(keys.len(), 1);
    }

    #[test]
    fn nested_structs_yield_no_key() {
        let keys = keys_for(&WithNested {
            auction_id: "a".into(),
            nested: Nested { value: 1 },
        });
        assert_eq!(keys.len(), 1);
    }

    #[test]
    fn some_yields_a_key_none_does_not() {
        let with_some = keys_for(&WithOption {
            user_id: "u".into(),
            maybe: Some(1),
        });
        let with_none = keys_for(&WithOption {
            user_id: "u".into(),
            maybe: None,
        });
        assert_eq!(with_some.len(), 2);
        assert_eq!(with_none.len(), 1);
        assert_eq!(with_some[0], with_none[0]);
    }

    #[test]
    fn map_entries_yield_one_key_each() {
        let keys = extract_lock_keys([
            &serde_json::json!({ "a": 1, "b": 2 }) as &dyn erased_serde::Serialize
        ]);
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn empty_maps_yield_no_keys() {
        let keys = extract_lock_keys([&serde_json::json!({}) as &dyn erased_serde::Serialize]);
        assert!(keys.is_empty());
    }

    #[test]
    fn identical_keys_dedup() {
        let keys = extract_lock_keys([
            &TwoScalars {
                auction_id: "a".into(),
                amount: 5,
            } as &dyn erased_serde::Serialize,
            &TwoScalars {
                auction_id: "a".into(),
                amount: 5,
            } as &dyn erased_serde::Serialize,
        ]);
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn empty_input_yields_no_keys() {
        let keys = extract_lock_keys(Vec::<&dyn erased_serde::Serialize>::new());
        assert!(keys.is_empty());
    }
}
