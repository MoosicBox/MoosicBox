//! An encoding session: the library's calls behind functions that cannot be misused.

use core::{
    ffi::{c_int, c_void},
    ptr, slice,
};

use moosicbox_video_encoder::EncodeError;

use crate::{
    driver::Display,
    ffi::{
        BUFFER_ENC_CODED, BUFFER_PACKED_HEADER_DATA, CODED_BAD_BITSTREAM,
        CONFIG_ENC_PACKED_HEADERS, CONFIG_RATE_CONTROL, CONFIG_RT_FORMAT, CodedBufferSegment,
        ConfigAttrib, FOURCC_NV12, FOURCC_P010, INVALID_ID, Id, Image, ImageFormat, LSB_FIRST,
        Misc, PROGRESSIVE, PackedHeader, Parameter, RT_FORMAT_YUV420, RT_FORMAT_YUV420_10,
        SURFACE_ATTRIB_SETTABLE, SURFACE_PIXEL_FORMAT, SurfaceAttrib, VALUE_INTEGER, Zeroed,
    },
    limits::Offer,
};

/// Surfaces for decoded pictures: the one being made, and the one it is predicted from.
const PICTURES: usize = 2;

/// The most pieces a coded picture is expected in; it is one slice, and drivers use one or two.
const MAX_SEGMENTS: usize = 1_024;

/// The shape of a session's surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// The size of the pictures.
    pub width: u32,
    pub height: u32,
    /// The size of the surfaces, at least that of the pictures.
    pub surface_width: u32,
    pub surface_height: u32,
    pub ten_bit: bool,
}

impl Shape {
    const fn rt_format(&self) -> u32 {
        if self.ten_bit {
            RT_FORMAT_YUV420_10
        } else {
            RT_FORMAT_YUV420
        }
    }

    const fn fourcc(&self) -> u32 {
        if self.ten_bit {
            FOURCC_P010
        } else {
            FOURCC_NV12
        }
    }

    /// Bytes in a row of the surface, of either plane.
    const fn row(&self) -> usize {
        self.surface_width as usize * if self.ten_bit { 2 } else { 1 }
    }

    /// The most bytes a coded picture takes: twice its size as it is, and room for headers.
    const fn coded_size(&self) -> u32 {
        self.surface_width * self.surface_height * if self.ten_bit { 6 } else { 3 } + (1 << 16)
    }
}

/// The two planes of a mapped image, each with its pitch.
pub struct Planes<'a> {
    pub luma: &'a mut [u8],
    pub luma_pitch: usize,
    pub chroma: &'a mut [u8],
    pub chroma_pitch: usize,
}

/// An encoding session on a display. Its ids are [`INVALID_ID`] until they are made.
pub struct Session {
    display: Display,
    shape: Shape,
    /// The headers the driver takes from us.
    packed_headers: u32,
    config: Id,
    context: Id,
    /// What is encoded.
    input: Id,
    pictures: [Id; PICTURES],
    coded: Id,
    image: Image,
}

impl Session {
    /// Makes a session for pictures of `shape`, coded as `offer` says, with rate control
    /// `rate_control` (a `VA_RC` mode).
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn new(
        display: Display,
        offer: &Offer,
        shape: Shape,
        rate_control: u32,
        packed_headers: u32,
    ) -> Result<Self, EncodeError> {
        let mut session = Self {
            display,
            shape,
            packed_headers,
            config: INVALID_ID,
            context: INVALID_ID,
            input: INVALID_ID,
            pictures: [INVALID_ID; PICTURES],
            coded: INVALID_ID,
            image: Image {
                id: INVALID_ID,
                ..Image::zeroed()
            },
        };
        session.create_config(offer, rate_control)?;
        session.create_image()?;
        session.start()?;
        Ok(session)
    }

    fn create_config(&mut self, offer: &Offer, rate_control: u32) -> Result<(), EncodeError> {
        let mut attributes = vec![
            ConfigAttrib {
                kind: CONFIG_RT_FORMAT,
                value: self.shape.rt_format(),
            },
            ConfigAttrib {
                kind: CONFIG_RATE_CONTROL,
                value: rate_control,
            },
        ];
        if self.packed_headers != 0 {
            attributes.push(ConfigAttrib {
                kind: CONFIG_ENC_PACKED_HEADERS,
                value: self.packed_headers,
            });
        }
        // SAFETY: the driver reads the attributes, as many as there are, and writes one id.
        let status = unsafe {
            (self.display.va().create_config)(
                self.display.raw(),
                offer.va_profile,
                offer.entrypoint,
                attributes.as_mut_ptr(),
                c_int::try_from(attributes.len()).unwrap_or(0),
                &raw mut self.config,
            )
        };
        self.display.check(status, "configuring the encoder")
    }

    fn create_surfaces(&mut self) -> Result<(), EncodeError> {
        let mut surfaces = [INVALID_ID; PICTURES + 1];
        let mut attribute = SurfaceAttrib::zeroed();
        attribute.kind = SURFACE_PIXEL_FORMAT;
        attribute.flags = SURFACE_ATTRIB_SETTABLE;
        attribute.value_type = VALUE_INTEGER;
        attribute.integer = self.shape.fourcc().cast_signed();
        // SAFETY: the driver reads one attribute and writes as many ids as there is room for.
        let status = unsafe {
            (self.display.va().create_surfaces)(
                self.display.raw(),
                self.shape.rt_format(),
                self.shape.surface_width,
                self.shape.surface_height,
                surfaces.as_mut_ptr(),
                u32::try_from(surfaces.len()).unwrap_or(0),
                &raw mut attribute,
                1,
            )
        };
        self.display.check(status, "allocating surfaces")?;
        [self.input, self.pictures[0], self.pictures[1]] = surfaces;
        Ok(())
    }

    fn destroy_surfaces(&mut self) {
        if self.input == INVALID_ID {
            return;
        }
        let mut surfaces = [self.input, self.pictures[0], self.pictures[1]];
        let count = c_int::try_from(surfaces.len()).unwrap_or(0);
        // SAFETY: made by the session together, destroyed once, and the context that used them
        // is gone.
        let status = unsafe {
            (self.display.va().destroy_surfaces)(self.display.raw(), surfaces.as_mut_ptr(), count)
        };
        self.display.freed(status, "surfaces");
        self.input = INVALID_ID;
        self.pictures = [INVALID_ID; PICTURES];
    }

    fn create_image(&mut self) -> Result<(), EncodeError> {
        let mut format = ImageFormat::zeroed();
        format.fourcc = self.shape.fourcc();
        format.byte_order = LSB_FIRST;
        format.bits_per_pixel = if self.shape.ten_bit { 24 } else { 12 };
        // SAFETY: the driver reads the format and fills in the image.
        let status = unsafe {
            (self.display.va().create_image)(
                self.display.raw(),
                &raw mut format,
                self.shape.surface_width.cast_signed(),
                self.shape.surface_height.cast_signed(),
                &raw mut self.image,
            )
        };
        if status != 0 {
            self.image.id = INVALID_ID;
        }
        self.display.check(status, "allocating an image")
    }

    /// Makes the surfaces, the context, which holds the state of the stream, and the buffer
    /// for its output.
    ///
    /// The surfaces are made anew with each context: drivers keep state of their own in a
    /// surface that held a reconstructed picture, which outlives the context. Mesa never
    /// forgets that it was in a context's picture buffer, and refuses it as the picture of the
    /// next context.
    fn start(&mut self) -> Result<(), EncodeError> {
        self.create_surfaces()?;
        let mut targets = [self.input, self.pictures[0], self.pictures[1]];
        // SAFETY: the configuration and surfaces are the session's; the driver reads the
        // surfaces, as many as there are, and writes one id.
        let status = unsafe {
            (self.display.va().create_context)(
                self.display.raw(),
                self.config,
                self.shape.surface_width.cast_signed(),
                self.shape.surface_height.cast_signed(),
                PROGRESSIVE,
                targets.as_mut_ptr(),
                c_int::try_from(targets.len()).unwrap_or(0),
                &raw mut self.context,
            )
        };
        self.display.check(status, "starting the encoder")?;
        // SAFETY: there is no data.
        self.coded =
            unsafe { self.create_buffer(BUFFER_ENC_CODED, self.shape.coded_size(), None) }?;
        Ok(())
    }

    /// Forgets the stream so far, the rate control's state and the reconstructed pictures
    /// included.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn restart(&mut self) -> Result<(), EncodeError> {
        self.stop();
        self.start()
    }

    fn stop(&mut self) {
        self.destroy_buffer(self.coded);
        self.coded = INVALID_ID;
        if self.context != INVALID_ID {
            // SAFETY: made by the session, destroyed once, and no picture is open.
            let status =
                unsafe { (self.display.va().destroy_context)(self.display.raw(), self.context) };
            self.display.freed(status, "context");
            self.context = INVALID_ID;
        }
        self.destroy_surfaces();
    }

    /// Makes a buffer of `size` bytes, holding a copy of what `data` points to.
    ///
    /// # Safety
    ///
    /// `data`, if any, must point to `size` readable bytes.
    unsafe fn create_buffer(
        &self,
        kind: u32,
        size: u32,
        data: Option<*const c_void>,
    ) -> Result<Id, EncodeError> {
        let mut id = INVALID_ID;
        // SAFETY: the driver copies `size` bytes from where `data` points, if anywhere, which
        // the caller vouches for, and writes one id. It does not write to the data, though the header has no `const`.
        let status = unsafe {
            (self.display.va().create_buffer)(
                self.display.raw(),
                self.context,
                kind,
                size,
                1,
                data.unwrap_or(ptr::null()).cast_mut(),
                &raw mut id,
            )
        };
        self.display.check(status, "allocating a buffer")?;
        Ok(id)
    }

    fn destroy_buffer(&self, id: Id) {
        if id != INVALID_ID {
            // SAFETY: made by the session, and destroyed once.
            let status = unsafe { (self.display.va().destroy_buffer)(self.display.raw(), id) };
            self.display.freed(status, "buffer");
        }
    }

    /// Maps a buffer while `read` runs with where it is.
    fn map<T>(
        &self,
        id: Id,
        read: impl FnOnce(*mut c_void) -> Result<T, EncodeError>,
    ) -> Result<T, EncodeError> {
        let mut data = ptr::null_mut();
        // SAFETY: the buffer is the session's; the driver writes one pointer.
        let status =
            unsafe { (self.display.va().map_buffer)(self.display.raw(), id, &raw mut data) };
        self.display.check(status, "mapping a buffer")?;
        let result = if data.is_null() {
            Err(EncodeError::Backend("a buffer is mapped nowhere".into()))
        } else {
            read(data)
        };
        // SAFETY: mapped above, and what `read` returned does not point into it.
        let status = unsafe { (self.display.va().unmap_buffer)(self.display.raw(), id) };
        self.display.check(status, "unmapping a buffer")?;
        result
    }

    /// Lets `fill` write the next picture, then continues its edges over the rest of the
    /// surface, so that what is coded beyond the picture is neither random nor costly.
    ///
    /// # Errors
    ///
    /// * What `fill` returns
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn upload(
        &mut self,
        fill: impl FnOnce(&mut Planes<'_>) -> Result<(), EncodeError>,
    ) -> Result<(), EncodeError> {
        let (image, shape) = (&self.image, &self.shape);
        self.map(image.buf, |data| {
            // SAFETY: the image's buffer holds `data_size` bytes, which nothing else uses
            // while it is mapped.
            let bytes =
                unsafe { slice::from_raw_parts_mut(data.cast::<u8>(), image.data_size as usize) };
            let mut planes = planes(bytes, image, shape)?;
            fill(&mut planes)?;
            let sample = if shape.ten_bit { 2 } else { 1 };
            let (width, height) = (shape.width as usize, shape.height as usize);
            let rows = shape.surface_height as usize;
            extend(
                planes.luma,
                planes.luma_pitch,
                (width * sample, shape.row()),
                (height, rows),
                sample,
            );
            extend(
                planes.chroma,
                planes.chroma_pitch,
                (width.div_ceil(2) * 2 * sample, shape.row()),
                (height.div_ceil(2), rows / 2),
                2 * sample,
            );
            Ok(())
        })?;
        let (width, height) = (shape.surface_width, shape.surface_height);
        // SAFETY: the surface and the image are the session's and of this size, and neither is
        // mapped or in use.
        let status = unsafe {
            (self.display.va().put_image)(
                self.display.raw(),
                self.input,
                image.id,
                0,
                0,
                width,
                height,
                0,
                0,
                width,
                height,
            )
        };
        self.display.check(status, "uploading a picture")
    }

    /// The surface for decoded picture number `index`, counted round.
    pub const fn picture(&self, index: usize) -> Id {
        self.pictures[index % PICTURES]
    }

    /// The buffer that the coded picture goes to.
    pub const fn coded(&self) -> Id {
        self.coded
    }

    /// Encodes the uploaded picture with the parameters that `describe` adds, and returns what
    /// the driver wrote.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn encode(
        &self,
        describe: impl FnOnce(&mut Parameters<'_>) -> Result<(), EncodeError>,
    ) -> Result<Vec<u8>, EncodeError> {
        let mut parameters = Parameters {
            session: self,
            buffers: Vec::new(),
        };
        describe(&mut parameters)?;
        let (va, raw) = (self.display.va(), self.display.raw());
        // SAFETY: the context and surface are the session's, and no picture is open.
        let status = unsafe { (va.begin_picture)(raw, self.context, self.input) };
        self.display.check(status, "beginning a picture")?;
        let count = c_int::try_from(parameters.buffers.len()).unwrap_or(0);
        // SAFETY: the picture is begun; the driver reads the ids, as many as there are, of
        // buffers that live until after it is synchronised.
        let rendered = unsafe {
            (va.render_picture)(raw, self.context, parameters.buffers.as_mut_ptr(), count)
        };
        // A refused parameter leaves the picture half described, and ending it then is not
        // safe: Mesa stops at the first refused buffer and, if that came before the picture's
        // parameters, ends the picture with no coded buffer and crashes. The next
        // `vaBeginPicture` starts afresh, as the drivers allow.
        self.display.check(rendered, "describing a picture")?;
        // SAFETY: the picture is begun and every parameter was taken.
        let ended = unsafe { (va.end_picture)(raw, self.context) };
        self.display.check(ended, "encoding a picture")?;
        // SAFETY: the surface is the session's.
        let status = unsafe { (va.sync_surface)(raw, self.input) };
        self.display.check(status, "finishing a picture")?;
        self.read()
    }

    /// Copies the pieces of the coded picture.
    fn read(&self) -> Result<Vec<u8>, EncodeError> {
        self.map(self.coded, |data| {
            let mut out = Vec::new();
            let mut next = data.cast::<CodedBufferSegment>().cast_const();
            for _ in 0..MAX_SEGMENTS {
                if next.is_null() {
                    return Ok(out);
                }
                // SAFETY: a mapped coded buffer is a list of these, ended by a null pointer.
                let segment = unsafe { &*next };
                if segment.status & CODED_BAD_BITSTREAM != 0 {
                    return Err(EncodeError::Backend("the driver coded garbage".into()));
                }
                if !segment.buf.is_null() {
                    // SAFETY: a segment points to `size` bytes, which last as long as the
                    // buffer is mapped.
                    out.extend_from_slice(unsafe {
                        slice::from_raw_parts(segment.buf.cast::<u8>(), segment.size as usize)
                    });
                }
                next = segment.next.cast::<CodedBufferSegment>().cast_const();
            }
            Err(EncodeError::Backend(
                "the coded picture is in endless pieces".into(),
            ))
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
        let (va, raw) = (self.display.va(), self.display.raw());
        if self.image.id != INVALID_ID {
            // SAFETY: made by the session, destroyed once, and not mapped.
            let status = unsafe { (va.destroy_image)(raw, self.image.id) };
            self.display.freed(status, "image");
        }
        if self.config != INVALID_ID {
            // SAFETY: made by the session, destroyed once, and the context that used it is
            // gone.
            let status = unsafe { (va.destroy_config)(raw, self.config) };
            self.display.freed(status, "configuration");
        }
    }
}

/// Finds the planes in the bytes of a mapped image.
fn planes<'a>(
    bytes: &'a mut [u8],
    image: &Image,
    shape: &Shape,
) -> Result<Planes<'a>, EncodeError> {
    let (luma_pitch, chroma_pitch) = (image.pitches[0] as usize, image.pitches[1] as usize);
    let (luma_start, chroma_start) = (image.offsets[0] as usize, image.offsets[1] as usize);
    let rows = shape.surface_height as usize;
    let fits = image.format.fourcc == shape.fourcc()
        && luma_pitch >= shape.row()
        && chroma_pitch >= shape.row()
        && luma_start + luma_pitch * rows <= chroma_start
        && chroma_start + chroma_pitch * rows / 2 <= bytes.len();
    if !fits {
        return Err(EncodeError::Backend(format!(
            "an image has an unexpected layout: pitches {:?}, offsets {:?}, {} bytes",
            image.pitches,
            image.offsets,
            bytes.len()
        )));
    }
    let (luma, chroma) = bytes.split_at_mut(chroma_start);
    Ok(Planes {
        luma: &mut luma[luma_start..],
        luma_pitch,
        chroma,
        chroma_pitch,
    })
}

/// Continues a plane from `row.0` bytes and `rows.0` rows to `row.1` and `rows.1` by repeating
/// its last `unit` bytes and its last row.
fn extend(plane: &mut [u8], pitch: usize, row: (usize, usize), rows: (usize, usize), unit: usize) {
    if row.0 < row.1 {
        for line in plane.chunks_mut(pitch).take(rows.0) {
            for start in (row.0..row.1).step_by(unit) {
                line.copy_within(row.0 - unit..row.0, start);
            }
        }
    }
    let last = (rows.0 - 1) * pitch;
    for index in rows.0..rows.1 {
        plane.copy_within(last..last + row.1, index * pitch);
    }
}

/// The parameters of a picture, in the order the driver gets them.
pub struct Parameters<'a> {
    session: &'a Session,
    buffers: Vec<Id>,
}

impl Parameters<'_> {
    /// Adds a structure.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn add<T: Parameter>(&mut self, parameter: &T) -> Result<(), EncodeError> {
        let size = u32::try_from(size_of::<T>()).unwrap_or(0);
        let data = ptr::from_ref(parameter).cast();
        // SAFETY: the data is a structure of this size.
        let id = unsafe { self.session.create_buffer(T::KIND, size, Some(data)) }?;
        self.buffers.push(id);
        Ok(())
    }

    /// Adds a miscellaneous parameter of the `VAEncMiscParameterType` `kind`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn add_misc<T>(&mut self, kind: u32, data: T) -> Result<(), EncodeError>
    where
        Misc<T>: Parameter,
    {
        self.add(&Misc { kind, data })
    }

    /// Adds a header we wrote, if the driver takes headers of its sort: `accepted` is the
    /// `VA_ENC_PACKED_HEADER` bit and `kind` the `VAEncPackedHeaderType`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn add_header(
        &mut self,
        accepted: u32,
        kind: u32,
        header: &Header,
    ) -> Result<(), EncodeError> {
        if self.session.packed_headers & accepted == 0 {
            return Ok(());
        }
        let mut parameter = PackedHeader::zeroed();
        parameter.kind = kind;
        parameter.bit_length = u32::try_from(header.bits).unwrap_or(0);
        parameter.has_emulation_bytes = 1;
        self.add(&parameter)?;
        let size = u32::try_from(header.data.len()).unwrap_or(0);
        let data = header.data.as_ptr().cast();
        // SAFETY: the data is as long as stated.
        let id = unsafe {
            self.session
                .create_buffer(BUFFER_PACKED_HEADER_DATA, size, Some(data))
        }?;
        self.buffers.push(id);
        Ok(())
    }
}

impl Drop for Parameters<'_> {
    fn drop(&mut self) {
        for id in &self.buffers {
            self.session.destroy_buffer(*id);
        }
    }
}

/// A header as it goes into the stream, start codes and emulation prevention included.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    pub data: Vec<u8>,
    /// How many bits of the data are the header's; slice data may begin within a byte.
    pub bits: usize,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn pictures_are_continued_to_the_surfaces_edges() {
        // 4x2 of pairs in rows of 6 bytes within a pitch of 7, to 3 rows.
        let mut plane = vec![
            1, 2, 3, 4, 0, 0, 9, //
            5, 6, 7, 8, 0, 0, 9, //
            0, 0, 0, 0, 0, 0, 9,
        ];
        extend(&mut plane, 7, (4, 6), (2, 3), 2);
        assert_eq!(
            plane,
            [
                1, 2, 3, 4, 3, 4, 9, //
                5, 6, 7, 8, 7, 8, 9, //
                5, 6, 7, 8, 7, 8, 9,
            ]
        );
    }

    #[test]
    fn images_of_another_layout_are_refused() {
        let shape = Shape {
            width: 16,
            height: 16,
            surface_width: 16,
            surface_height: 16,
            ten_bit: false,
        };
        let mut image = Image::zeroed();
        image.format.fourcc = FOURCC_NV12;
        image.pitches = [16, 16, 0];
        image.offsets = [0, 256, 0];
        let mut bytes = vec![0; 384];
        assert!(planes(&mut bytes, &image, &shape).is_ok());
        assert!(planes(&mut bytes[..383], &image, &shape).is_err());
        image.offsets[1] = 255;
        assert!(planes(&mut bytes, &image, &shape).is_err());
        image.offsets[1] = 256;
        image.format.fourcc = FOURCC_P010;
        assert!(planes(&mut bytes, &image, &shape).is_err());
    }
}
