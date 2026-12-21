//! Video encoding abstraction and the built-in zero-dependency H.264 encoder.

#[cfg(feature = "h264")]
pub mod bitstream;
#[cfg(feature = "h264")]
pub mod h264;
#[cfg(feature = "h264")]
pub mod h264_cavlc;
#[cfg(feature = "h264")]
pub(crate) mod h264_deblock;

use crate::config::{EncoderPreference, VideoCodec, VideoProfile};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, NormalizedFrame};
use crate::time::{MediaDuration, MediaTime};

#[cfg(feature = "h264")]
pub use h264::H264Encoder;

/// One encoded video access unit in AVCC (4-byte length-prefixed NAL) format.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub track_id: u32,
    pub pts: MediaTime,
    pub dts: MediaTime,
    pub duration: MediaDuration,
    pub keyframe: bool,
    /// Length-prefixed NAL units (AVCC). SPS/PPS travel in [`VideoEncoder::extradata`].
    pub data: Vec<u8>,
    pub sequence: u64,
}

impl EncodedPacket {
    pub fn payload_len(&self) -> usize {
        self.data.len()
    }
}

#[derive(Debug, Clone)]
pub struct VideoEncoderConfig {
    pub codec: VideoCodec,
    pub profile: VideoProfile,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub keyframe_interval: MediaDuration,
    pub input_format: FrameFormat,
}

/// A description of an encoder implementation available in this build.
#[derive(Debug, Clone)]
pub struct VideoCodecCapability {
    pub codec: VideoCodec,
    pub profiles: Vec<VideoProfile>,
    pub hardware: bool,
    pub implementation: &'static str,
    pub max_width: u32,
    pub max_height: u32,
    pub supported_inputs: Vec<FrameFormat>,
}

/// Common interface for video encoders.
pub trait VideoEncoder: Send {
    fn configure(&mut self, config: &VideoEncoderConfig) -> Result<()>;
    /// Submit a frame by value. Implementations take ownership and never retain a borrow.
    fn submit(&mut self, frame: NormalizedFrame) -> Result<()>;
    /// Non-blocking dequeue of the next encoded packet, if any.
    fn poll_packet(&mut self) -> Option<EncodedPacket>;
    fn request_keyframe(&mut self);
    /// Flush internal buffering and return every remaining packet.
    fn flush(&mut self) -> Result<Vec<EncodedPacket>>;
    /// Codec configuration record (AVCDecoderConfigurationRecord for H.264).
    fn extradata(&self) -> Option<&[u8]>;
    fn name(&self) -> &'static str;
}

/// Capability discovery for the built-in video encoders.
pub fn video_encoder_capabilities() -> Vec<VideoCodecCapability> {
    #[cfg(feature = "h264")]
    {
        vec![VideoCodecCapability {
            codec: VideoCodec::H264,
            profiles: vec![VideoProfile::Baseline],
            hardware: false,
            implementation: "rsre-native-h264",
            max_width: 7680,
            max_height: 4320,
            supported_inputs: vec![FrameFormat::Nv12, FrameFormat::Bgra8],
        }]
    }
    #[cfg(not(feature = "h264"))]
    {
        Vec::new()
    }
}

/// Create the built-in encoder for `codec`/`profile`. Only the self-developed H.264 Baseline
/// software encoder exists in this build; unsupported selections fail explicitly.
pub fn create_video_encoder(
    codec: VideoCodec,
    profile: VideoProfile,
    preference: EncoderPreference,
) -> Result<Box<dyn VideoEncoder>> {
    match codec {
        VideoCodec::H264 => {
            #[cfg(feature = "h264")]
            {
                if profile != VideoProfile::Baseline {
                    return Err(RsreError::encode(
                        ErrorCode::EncoderUnsupported,
                        "self-developed H.264 encoder supports Baseline profile only",
                    ));
                }
                let _ = preference; // Auto and Software both select the built-in software encoder.
                Ok(Box::new(H264Encoder::new()))
            }
            #[cfg(not(feature = "h264"))]
            {
                let _ = (profile, preference);
                Err(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "H.264 encoder is not compiled into this build (enable the `h264` feature)",
                ))
            }
        }
        VideoCodec::Hevc | VideoCodec::Av1 => Err(RsreError::encode(
            ErrorCode::EncoderUnsupported,
            format!("{} encoding is not implemented in this build", codec.name()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_rejects_unimplemented_codecs() {
        let err = create_video_encoder(
            VideoCodec::Hevc,
            VideoProfile::Baseline,
            EncoderPreference::Auto,
        )
        .err()
        .unwrap();
        assert_eq!(err.code(), ErrorCode::EncoderUnsupported);
        assert!(
            create_video_encoder(
                VideoCodec::H264,
                VideoProfile::Baseline,
                EncoderPreference::Auto
            )
            .is_err()
                == cfg!(not(feature = "h264"))
        );
        #[cfg(feature = "h264")]
        {
            assert!(create_video_encoder(
                VideoCodec::H264,
                VideoProfile::Main,
                EncoderPreference::Auto
            )
            .is_err());
            assert!(create_video_encoder(
                VideoCodec::H264,
                VideoProfile::Baseline,
                EncoderPreference::Auto
            )
            .is_ok());
        }
        #[cfg(not(feature = "h264"))]
        assert!(video_encoder_capabilities().is_empty());
    }
}
