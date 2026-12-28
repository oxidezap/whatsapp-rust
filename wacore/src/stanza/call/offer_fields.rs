use super::*;

/// The `device_orientation` a `<video>` advertisement child carries, in quarter
/// turns.
///
/// One definition for the offer and the accept, and deliberately the same
/// filter the mid-call `<video>` parser applies: a value outside `0..=3` is a
/// peer counting something other than quarter turns, and folding it into range
/// would stamp every frame with a rotation nobody announced. `None` there means
/// "not announced", which the caller already has to handle for a `<video>` that
/// carries no rotation at all.
pub(super) fn parse_video_orientation(node: &NodeRef<'_>) -> Option<u8> {
    node.attrs()
        .optional_string("device_orientation")
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|orientation| *orientation <= 3)
}

pub(super) fn parse_audio_codec(node: &NodeRef<'_>) -> Result<CallAudioCodec, CallParseError> {
    let mut a = node.attrs();
    let enc = a
        .required_string("enc")
        .map_err(|source| {
            CallParseError::MissingAudioEncoding(crate::error::BoxedErrorSource::new(source))
        })?
        .into_owned();
    let rate_raw = a
        .optional_u64("rate")
        .ok_or_else(|| CallParseError::InvalidAudioRate {
            encoding: enc.clone(),
        })?;
    let rate = u32::try_from(rate_raw).map_err(|_| CallParseError::AudioRateOverflow {
        encoding: enc.clone(),
        rate: rate_raw,
    })?;
    a.finish().map_err(|source| CallParseError::Attributes {
        node: "audio",
        source: crate::error::BoxedErrorSource::new(source),
    })?;
    Ok(CallAudioCodec { enc, rate })
}
