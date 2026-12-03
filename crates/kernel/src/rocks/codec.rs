//! Encoding of types stored in RocksDB SQL tables. Existing key and value
//! bytes are part of the on-disk format.

use std::marker::PhantomData;

pub(crate) struct TableDefinition<K, V> {
    name: &'static str,
    types: PhantomData<(K, V)>,
}

impl<K, V> Copy for TableDefinition<K, V> {}

impl<K, V> Clone for TableDefinition<K, V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K, V> TableDefinition<K, V> {
    pub(crate) const fn new(name: &'static str) -> Self {
        assert!(!name.is_empty());
        Self {
            name,
            types: PhantomData,
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        self.name
    }
}

pub(crate) trait Value: 'static {
    type SelfType<'a>;
    type AsBytes<'a>: AsRef<[u8]>;

    const WIDTH: Option<usize> = None;
    const NAME: &'static str;

    fn from_bytes(data: &[u8]) -> Self::SelfType<'_>;
    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a>;

    fn valid(data: &[u8]) -> bool {
        Self::WIDTH.is_none_or(|width| data.len() == width)
    }
}

pub(crate) trait Key: Value {
    // Numeric keys use big endian for bytewise RocksDB ordering. Values
    // preserve the little-endian encoding used in existing stores.
    const REVERSE_BYTES: bool = false;
}

impl Value for &'static str {
    type SelfType<'a> = &'a str;
    type AsBytes<'a> = &'a [u8];
    const NAME: &'static str = "&str";

    fn from_bytes(data: &[u8]) -> Self::SelfType<'_> {
        std::str::from_utf8(data).expect("validated UTF-8")
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        value.as_bytes()
    }

    fn valid(data: &[u8]) -> bool {
        std::str::from_utf8(data).is_ok()
    }
}
impl Key for &'static str {}

impl Value for &'static [u8] {
    type SelfType<'a> = &'a [u8];
    type AsBytes<'a> = &'a [u8];
    const NAME: &'static str = "&[u8]";

    fn from_bytes(data: &[u8]) -> Self::SelfType<'_> {
        data
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        value
    }
}
impl Key for &'static [u8] {}

impl Value for u64 {
    type SelfType<'a> = Self;
    type AsBytes<'a> = [u8; 8];
    const WIDTH: Option<usize> = Some(8);
    const NAME: &'static str = "u64";

    fn from_bytes(data: &[u8]) -> Self {
        Self::from_le_bytes(data.try_into().expect("validated u64 width"))
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        value.to_le_bytes()
    }
}
impl Key for u64 {
    const REVERSE_BYTES: bool = true;
}

impl Value for u8 {
    type SelfType<'a> = Self;
    type AsBytes<'a> = [u8; 1];
    const WIDTH: Option<usize> = Some(1);
    const NAME: &'static str = "u8";

    fn from_bytes(data: &[u8]) -> Self {
        data[0]
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        [*value]
    }
}

impl Value for bool {
    type SelfType<'a> = Self;
    type AsBytes<'a> = [u8; 1];
    const NAME: &'static str = "bool";

    fn from_bytes(data: &[u8]) -> Self {
        data[0] == 1
    }

    fn as_bytes<'a, 'b: 'a>(value: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        [u8::from(*value)]
    }

    fn valid(data: &[u8]) -> bool {
        matches!(data, [0] | [1])
    }
}

impl Value for () {
    type SelfType<'a> = Self;
    type AsBytes<'a> = [u8; 0];
    const WIDTH: Option<usize> = Some(0);
    const NAME: &'static str = "()";

    fn from_bytes(_: &[u8]) -> Self {}

    fn as_bytes<'a, 'b: 'a>(_: &'a Self::SelfType<'b>) -> Self::AsBytes<'a> {
        []
    }
}
