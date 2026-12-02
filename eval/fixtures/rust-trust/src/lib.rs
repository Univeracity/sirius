pub mod buffer;
pub mod codec;
pub mod store;

#[cfg(test)]
mod tests {
    use crate::buffer::ByteView;
    use crate::codec::decode_u16_be;
    use crate::store::KvStore;

    #[test]
    fn reads_byte_and_decodes_u16() {
        let view = ByteView::new(&[0x01, 0x02, 0x03]);
        assert_eq!(view.get_unchecked_byte(1), 0x02);
        assert_eq!(decode_u16_be(&[0x01, 0x02]), 0x0102);
    }

    #[test]
    fn store_put_and_get() {
        let mut st = KvStore::new();
        st.put("k", "v");
        assert_eq!(st.get_or_panic("k"), "v");
    }
}
