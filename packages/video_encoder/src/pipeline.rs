//! From a backend's own API to the pipeline's encoder trait.

use moosicbox_video_pipeline::{
    EncodedVideoPacket, ErrorKind, FramePool, PipelineError, Result, VideoEncoder, VideoFrame,
};
use moosicbox_video_pipeline_models::{CodecConfig, Rational, Timestamp};

use crate::{EncodeError, EncodedPacket, InputFrame, Plane};

/// What a backend implements: frames in display order in, packets in decoding order out.
///
/// It is the pipeline's [`VideoEncoder`] without the pipeline's memory management, so frames
/// can come from anywhere; [`PipelineEncoder`] turns any of them into the latter.
pub trait Encoder: Send {
    /// The decoder configuration record (`avcC`, `hvcC`, `av1C`) for the init segment.
    fn config(&self) -> &CodecConfig;

    /// Encodes `frame`, as a keyframe if `force_key`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Flushed`] after [`Encoder::flush`]
    /// * [`EncodeError::Frame`] if the frame has another shape than the settings say, or its
    ///   time does not follow the frame before
    /// * [`EncodeError::Backend`] or [`EncodeError::Output`] if the backend fails
    fn send(&mut self, frame: &InputFrame<'_>, force_key: bool) -> Result<(), EncodeError>;

    /// The next packet, if one is ready.
    fn receive(&mut self) -> Option<EncodedPacket>;

    /// Ends the stream: every packet still held back becomes ready. Doing so again does
    /// nothing.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] or [`EncodeError::Output`] if the backend fails
    fn flush(&mut self) -> Result<(), EncodeError>;
}

impl From<EncodeError> for PipelineError {
    fn from(error: EncodeError) -> Self {
        let kind = match error {
            EncodeError::Settings(_) | EncodeError::Unsupported(_) | EncodeError::NoLevel(_) => {
                ErrorKind::Unsupported
            }
            EncodeError::Flushed => ErrorKind::Closed,
            EncodeError::Frame(_) | EncodeError::Output(_) | EncodeError::Backend(_) => {
                ErrorKind::Encode
            }
        };
        Self::from_source(kind, error)
    }
}

/// A backend's encoder as the pipeline's [`VideoEncoder`].
#[derive(Debug)]
pub struct PipelineEncoder<E> {
    encoder: E,
    /// How long a frame is shown that does not say.
    frame_duration: Timestamp,
    /// For frames that come in device memory.
    pool: FramePool,
}

impl<E: Encoder> PipelineEncoder<E> {
    /// Wraps `encoder`, opened for `frame_rate` frames per second.
    #[must_use]
    pub fn new(encoder: E, frame_rate: Rational) -> Self {
        Self {
            encoder,
            frame_duration: Timestamp::new(1, frame_rate.inverse()),
            pool: FramePool::new(1),
        }
    }
}

impl<E: Encoder> VideoEncoder for PipelineEncoder<E> {
    fn config(&self) -> &CodecConfig {
        self.encoder.config()
    }

    fn send(&mut self, frame: VideoFrame, force_key: bool) -> Result<()> {
        let frame = frame.to_cpu(&self.pool)?;
        let planes: Vec<_> = (0..)
            .map_while(|index| frame.plane(index))
            .map(|plane| Plane {
                data: plane.data,
                stride: plane.stride,
            })
            .collect();
        let duration = frame.duration().unwrap_or(self.frame_duration);
        let input = InputFrame::new(*frame.spec(), &planes, frame.pts(), duration)?;
        Ok(self.encoder.send(&input, force_key)?)
    }

    fn receive(&mut self) -> Result<Option<EncodedVideoPacket>> {
        Ok(self.encoder.receive().map(|packet| EncodedVideoPacket {
            dts: Some(packet.dts),
            duration: Some(packet.duration),
            keyframe: packet.key,
            ..EncodedVideoPacket::new(packet.data, packet.pts)
        }))
    }

    fn flush(&mut self) -> Result<()> {
        Ok(self.encoder.flush()?)
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, sync::Arc};

    use moosicbox_video_pipeline::{DeviceFrame, PooledPlanes};
    use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat, Unsupported};
    use pretty_assertions::assert_eq;

    use super::*;

    /// "Encodes" a frame as its samples.
    struct Raw {
        config: CodecConfig,
        packet: Option<EncodedPacket>,
        flushed: bool,
    }

    impl Encoder for Raw {
        fn config(&self) -> &CodecConfig {
            &self.config
        }

        fn send(&mut self, frame: &InputFrame<'_>, force_key: bool) -> Result<(), EncodeError> {
            if self.flushed {
                return Err(EncodeError::Flushed);
            }
            let mut planes = Default::default();
            frame.copy_planar(&mut planes);
            self.packet = Some(EncodedPacket {
                data: planes.concat(),
                pts: frame.pts(),
                dts: frame.pts(),
                duration: frame.duration(),
                key: force_key,
            });
            Ok(())
        }

        fn receive(&mut self) -> Option<EncodedPacket> {
            self.packet.take()
        }

        fn flush(&mut self) -> Result<(), EncodeError> {
            self.flushed = true;
            Ok(())
        }
    }

    /// Grey, in "device memory".
    #[derive(Debug)]
    struct Grey;

    impl DeviceFrame for Grey {
        fn backend(&self) -> &'static str {
            "grey"
        }

        fn download(&self, _: &FrameSpec, planes: &mut PooledPlanes) -> Result<()> {
            for plane in planes.planes_mut().into_iter().flatten() {
                plane.data.fill(128);
            }
            Ok(())
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn encoder() -> PipelineEncoder<Raw> {
        let raw = Raw {
            config: CodecConfig::Avc(vec![1]),
            packet: None,
            flushed: false,
        };
        PipelineEncoder::new(raw, Rational::new(25, 1).unwrap())
    }

    #[test]
    fn frames_go_in_without_padding_and_packets_come_out_timed() {
        let mut encoder = encoder();
        let spec = FrameSpec::new(PixelFormat::Yuv420p, 4, 2).unwrap();
        let pts = Timestamp::new(7, Rational::MILLISECONDS);
        let mut frame = FramePool::new(1).black_frame(spec, pts).unwrap();
        encoder.send(frame.clone(), true).unwrap();
        let packet = encoder.receive().unwrap().unwrap();
        assert_eq!(
            packet.data[..],
            [16, 16, 16, 16, 16, 16, 16, 16, 128, 128, 128, 128]
        );
        assert_eq!(
            (packet.pts, packet.dts, packet.keyframe),
            (pts, Some(pts), true)
        );
        let one_frame = Timestamp::new(1, Rational::per_second(25));
        assert_eq!(packet.duration, Some(one_frame));

        frame.set_duration(Some(pts));
        encoder.send(frame, false).unwrap();
        let packet = encoder.receive().unwrap().unwrap();
        assert_eq!((packet.duration, packet.keyframe), (Some(pts), false));
        assert!(encoder.receive().unwrap().is_none());
    }

    #[test]
    fn device_frames_are_downloaded_first() {
        let mut encoder = encoder();
        let spec = FrameSpec::new(PixelFormat::Nv12, 2, 2).unwrap();
        let frame = VideoFrame::from_device(spec, Arc::new(Grey), Timestamp::zero(Rational::ONE));
        encoder.send(frame, false).unwrap();
        assert_eq!(encoder.receive().unwrap().unwrap().data[..], [128; 6]);
    }

    #[test]
    fn errors_keep_their_kind_and_cause() {
        let mut encoder = encoder();
        encoder.flush().unwrap();
        let spec = FrameSpec::new(PixelFormat::Nv12, 2, 2).unwrap();
        let frame = FramePool::new(1).frame(spec, Timestamp::zero(Rational::ONE));
        let error = encoder.send(frame.unwrap(), false).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Closed);
        let cause = error.source().unwrap().downcast_ref::<EncodeError>();
        assert_eq!(cause, Some(&EncodeError::Flushed));

        let kind = |error: EncodeError| PipelineError::from(error).kind;
        let unavailable = Unsupported::Unavailable(String::new());
        assert_eq!(kind(unavailable.into()), ErrorKind::Unsupported);
        assert_eq!(kind(EncodeError::Backend(String::new())), ErrorKind::Encode);
    }
}
