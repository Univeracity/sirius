/// Slice view containing an intentional `unsafe` raw pointer read for trust-refactor tasks.
pub struct ByteView<'a> {
    data: &'a [u8],
}

impl<'a> ByteView<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Intentional `unsafe` hazard to be replaced with safe checked indexing.
    pub fn get_unchecked_byte(&self, idx: usize) -> u8 {
        unsafe { *self.data.as_ptr().add(idx) }
    }
}
