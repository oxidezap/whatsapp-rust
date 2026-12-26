pub mod error;
pub mod frame_encoder;
pub mod noise_socket;
pub mod sent_frame_tap;

pub use error::{EncryptSendError, EncryptSendErrorKind, EncryptSendResult, Result, SocketError};
pub use noise_socket::{
    FrameBody, INLINE_ENCRYPT_THRESHOLD, MAX_BATCH_FRAMES, MAX_BATCH_WIRE_BYTES, NoiseSocket,
    OUT_BUF_IDLE_CAPACITY, SMALL_BATCHES_BEFORE_SHRINK, SendObservers, SendResult, TAG_LEN,
    frame_wire_len, should_release_batch_buffer,
};
pub use sent_frame_tap::SentFrameTap;
