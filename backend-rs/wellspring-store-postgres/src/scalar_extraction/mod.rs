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
            .expect("payload extraction produced an unexpected error");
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
        let key = key.to_le_bytes();

        // The value is hashed before anything is pushed: a non-scalar value
        // is not a dimension — the design doc defines a dimension as a
        // top-level *scalar* property (events/dynamic-consistency-boundary.md)
        // — so the pair contributes no lock keys and is skipped here without
        // poisoning the key list. (`serialize_none` for instance reports
        // `NotScalar`, so an `Option` dimension carries keys only when it is
        // `Some`; a non-scalar property can match no selector constraint this
        // app's clause language builds, and the read side derives its keys
        // from the same extraction, so a skipped pair is skipped
        // consistently on both sides.) The hash state is dirtied by the
        // failed extraction and reset back to the builder's default — the
        // map arms below apply the same reset (they are currently
        // unreachable: `serialize_map` hands out `NopSerializer`, so a map
        // value never descends here).
        let value_hash = match {
            self.hash.reset();
            self.hash.update(&key);
            value.serialize(ScalarHasher {
                hash: &mut *self.hash,
            })
        } {
            Ok(()) => self.hash.digest(),
            Err(ExtractorErr::NotScalar) => {
                self.hash.reset();
                return Ok(());
            }
            Err(error) => return Err(error),
        };

        self.output.key_keys.push(u64::from_le_bytes(key) as i64);

        self.hash.reset();
        self.hash.update(&key);
        self.hash.update(&value_hash.to_le_bytes());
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

        // Same skip rule as the struct-field arm: a non-scalar value is not
        // a dimension, so the pair contributes no keys.
        match value.serialize(ScalarHasher {
            hash: &mut self.hash,
        }) {
            Ok(()) => {}
            Err(ExtractorErr::NotScalar) => {
                self.hash.reset();
                return Ok(());
            }
            Err(error) => return Err(error),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;

    const USER_ID: i32 = 42;

    fn lock_keys(event: &impl serde::Serialize) -> LockKeys {
        let mut builder = LockKeysBuilder::default();
        builder.append_dimension(event);
        builder.finish()
    }

    #[derive(Serialize)]
    struct Plain {
        #[serde(rename = "userId")]
        user_id: i32,
        #[serde(rename = "name")]
        name: String,
    }

    // The shape the app's events commit: derived payloads where `None`
    // serializes as a JSON-null field, mirroring the provisioning events.
    #[derive(Serialize)]
    struct Optional {
        #[serde(rename = "userId")]
        user_id: i32,
        #[serde(rename = "name")]
        name: Option<String>,
        #[serde(rename = "profilePictureUrl")]
        profile_picture_url: Option<String>,
        #[serde(rename = "role")]
        role: Option<String>,
    }

    // The vectors the app's events carry: image payloads are nested structs
    // inside a sequence.
    #[derive(Serialize)]
    struct WithImages {
        #[serde(rename = "auctionId")]
        auction_id: i32,
        #[serde(rename = "images")]
        images: Vec<String>,
    }

    #[test]
    fn an_option_value_locks_the_same_keys_as_its_plain_form() {
        let plain = lock_keys(&Plain {
            user_id: USER_ID,
            name: "Bidder".into(),
        });
        let optional = lock_keys(&Optional {
            user_id: USER_ID,
            name: Some("Bidder".into()),
            profile_picture_url: None,
            role: None,
        });

        assert_eq!(plain.key_keys, optional.key_keys);
        assert_eq!(plain.kv_keys, optional.kv_keys);
    }

    #[derive(Serialize)]
    struct OnlyUser {
        #[serde(rename = "userId")]
        user_id: i32,
    }

    #[test]
    fn a_none_value_is_not_a_dimension() {
        let with_value = lock_keys(&Optional {
            user_id: USER_ID,
            name: Some("Bidder".into()),
            profile_picture_url: Some("p".into()),
            role: Some("Admin".into()),
        });
        let with_none = lock_keys(&Optional {
            user_id: USER_ID,
            name: None,
            profile_picture_url: None,
            role: None,
        });

        // A `None` field serializes as a JSON null, which is not a scalar
        // dimension: neither the shared field key nor the (field, value)
        // pair locks, while every `Some` sibling stays keyed.
        assert_eq!(with_value.key_keys.len(), 4);
        assert_eq!(with_value.kv_keys.len(), 4);
        // What remains is exactly the scalar sibling's dimension.
        let only_user = lock_keys(&OnlyUser { user_id: USER_ID });
        assert_eq!(with_none.key_keys, only_user.key_keys);
        assert_eq!(with_none.kv_keys, only_user.kv_keys);
    }

    #[test]
    fn a_sequence_value_is_not_a_dimension() {
        let keys = lock_keys(&WithImages {
            auction_id: USER_ID,
            images: vec!["a".into(), "b".into()],
        });

        // Only the auction id is a dimension: the image list locks nothing,
        // whether populated or empty.
        assert_eq!(keys.key_keys.len(), 1);
        assert_eq!(keys.kv_keys.len(), 1);

        let empty = lock_keys(&WithImages {
            auction_id: USER_ID,
            images: Vec::new(),
        });
        assert_eq!(empty.key_keys, keys.key_keys);
        assert_eq!(empty.kv_keys, keys.kv_keys);
    }

    #[test]
    fn finish_sorts_and_dedups_the_keys() {
        let mut builder = LockKeysBuilder::default();
        builder.append_dimension(&Plain {
            user_id: USER_ID,
            name: "Bidder".into(),
        });
        // A second append of the same event hashes to the same entries.
        builder.append_dimension(&Plain {
            user_id: USER_ID,
            name: "Bidder".into(),
        });
        let keys = builder.finish();

        assert_eq!(keys.key_keys.len(), 2);
        assert_eq!(keys.kv_keys.len(), 2);
        let mut sorted_key_keys = keys.key_keys.clone();
        sorted_key_keys.sort_unstable();
        assert_eq!(keys.key_keys, sorted_key_keys);
        let mut sorted_kv_keys = keys.kv_keys.clone();
        sorted_kv_keys.sort_unstable();
        assert_eq!(keys.kv_keys, sorted_kv_keys);
    }

    #[test]
    fn different_values_of_one_field_do_not_share_a_pair_key() {
        let first = lock_keys(&Plain {
            user_id: USER_ID,
            name: "Bidder".into(),
        });
        let second = lock_keys(&Plain {
            user_id: USER_ID,
            name: "Admin".into(),
        });

        // The field key is shared; the pair key differs, so commits on the
        // same field with different values do not serialize on the pair.
        // Only the second scalar's pair (the equal user id here) is common.
        assert_eq!(first.key_keys, second.key_keys);
        assert_eq!(
            first
                .kv_keys
                .iter()
                .filter(|key| second.kv_keys.contains(key))
                .count(),
            1
        );
    }
}
