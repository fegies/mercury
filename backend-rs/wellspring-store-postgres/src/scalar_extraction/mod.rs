mod nop_serializer;

use serde::{
    Serialize,
    ser::{SerializeMap, SerializeStruct, SerializeStructVariant},
};
use xxhash_rust::xxh3::Xxh3Default;

use crate::scalar_extraction::nop_serializer::NopSerializer;

pub struct LockKeysBuilder {
    inner: LockKeys,
}

impl Default for LockKeysBuilder {
    fn default() -> Self {
        Self {
            inner: LockKeys {
                kv_keys: Vec::new(),
                key_keys: Vec::new(),
                _private: (),
            },
        }
    }
}

pub struct LockKeys {
    pub kv_keys: Vec<i64>,
    pub key_keys: Vec<i64>,
    _private: (),
}

impl LockKeysBuilder {
    pub fn finish(mut self) -> LockKeys {
        self.inner.key_keys.sort_unstable();
        self.inner.key_keys.dedup();
        self.inner.kv_keys.sort_unstable();
        self.inner.kv_keys.dedup();
        self.inner
    }

    pub fn append_dimension(&mut self, object: &dyn erased_serde::Serialize) {
        object
            .serialize(LockKeySerializer {
                hash: &mut Xxh3Default::new(),
                keys: &mut self.inner,
            })
            .expect("extraction cannot fail");
    }

    pub fn push_conflicting_dimension(&mut self, key: &[u8]) {
        let mut hash = Xxh3Default::default();
        hash.update(key);

        // intentionally push the dimension to the ones where normally the kvs live.
        // this will make it conflict with the shared locks of the writers
        self.inner.kv_keys.push(hash.digest() as i64);
    }
}

struct LockKeySerializer<'buf> {
    hash: &'buf mut Xxh3Default,
    keys: &'buf mut LockKeys,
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
            entry_key_hash: None,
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
    type SerializeMap = NopSerializer;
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
        // self.descender()
        Ok(NopSerializer)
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
    output: &'a mut LockKeys,
    hash: &'a mut Xxh3Default,
    entry_key_hash: Option<u64>,
}

impl<'a> DimDescender<'a> {
    /// HMAC-style construction do deal with keys of differing lengths
    /// Not crypographically secure, but so is our hash
    fn scalar_field<T>(&mut self, key: &[u8], value: &T) -> Result<(), ExtractorErr>
    where
        T: ?Sized + Serialize,
    {
        self.hash.reset();
        self.hash.update(key);
        let key = self.hash.digest();
        self.output.key_keys.push(key as i64);
        let key = key.to_le_bytes();

        self.hash.reset();
        self.hash.update(&key);
        value.serialize(ScalarHasher {
            hash: &mut *self.hash,
        })?;

        let inner_hash = self.hash.digest();

        self.hash.reset();
        self.hash.update(&key);
        self.hash.update(&inner_hash.to_le_bytes());
        self.output.kv_keys.push(self.hash.digest() as i64);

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
                self.entry_key_hash = Some(self.hash.digest());
            }
            Err(ExtractorErr::NotScalar) => {
                self.hash.reset();
                self.entry_key_hash = None;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn serialize_value<T>(&mut self, value: &T) -> Result<(), Self::Error>
    where
        T: ?Sized + Serialize,
    {
        let Some(key_hash) = self.entry_key_hash else {
            return Ok(());
        };

        self.hash.reset();
        self.hash.update(&key_hash.to_le_bytes());
        value.serialize(ScalarHasher {
            hash: &mut self.hash,
        })?;
        let inner_hash = self.hash.digest();

        self.hash.reset();
        self.hash.update(&key_hash.to_le_bytes());
        self.hash.update(&inner_hash.to_le_bytes());

        self.output.kv_keys.push(self.hash.digest() as i64);
        self.output.key_keys.push(key_hash as i64);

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
