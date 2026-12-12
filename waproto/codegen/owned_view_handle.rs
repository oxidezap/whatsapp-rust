#[cfg(not(doc))]
mod __shared_owned_view_handle {
    use crate::protobuf::{
        DecodeError, DecodeOptions, OwnedView, OwnedViewSource, ViewReborrow, bytes::Bytes,
    };

    pub trait HandleName {
        const HANDLE_NAME: &'static str;
    }

    #[derive(Clone)]
    pub struct OwnedViewHandle<V>(OwnedView<V>);

    impl<V: ViewReborrow + OwnedViewSource> OwnedViewHandle<V> {
        #[inline]
        pub fn decode(bytes: Bytes) -> Result<Self, DecodeError> {
            Ok(Self(OwnedView::decode(bytes)?))
        }

        #[inline]
        pub fn decode_with_options(
            bytes: Bytes,
            options: &DecodeOptions,
        ) -> Result<Self, DecodeError> {
            Ok(Self(OwnedView::decode_with_options(bytes, options)?))
        }

        #[inline]
        pub fn from_owned(message: &V::Owned) -> Result<Self, DecodeError> {
            Ok(Self(OwnedView::from_owned(message)?))
        }

        #[inline]
        pub fn view(&self) -> &V::Reborrowed<'_> {
            self.0.reborrow()
        }

        #[inline]
        pub fn to_owned_message(&self) -> V::Owned {
            self.0.to_owned_message()
        }

        #[inline]
        pub fn bytes(&self) -> &Bytes {
            self.0.bytes()
        }

        #[inline]
        pub fn into_bytes(self) -> Bytes {
            self.0.into_bytes()
        }
    }

    impl<V: std::fmt::Debug + HandleName> std::fmt::Debug for OwnedViewHandle<V> {
        #[inline]
        fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            out.debug_tuple(V::HANDLE_NAME).field(&self.0).finish()
        }
    }

    impl<V> From<OwnedView<V>> for OwnedViewHandle<V> {
        #[inline]
        fn from(value: OwnedView<V>) -> Self {
            Self(value)
        }
    }

    impl<V> From<OwnedViewHandle<V>> for OwnedView<V> {
        #[inline]
        fn from(value: OwnedViewHandle<V>) -> Self {
            value.0
        }
    }

    impl<V> AsRef<OwnedView<V>> for OwnedViewHandle<V> {
        #[inline]
        fn as_ref(&self) -> &OwnedView<V> {
            &self.0
        }
    }
}
