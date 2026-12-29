//! Images for the clipboard history, with the Windows Imaging Component (WIC):
//! clipboard bitmaps (CF_DIB) to PNG, PNG to pixels, and small thumbnails.
//!
//! Every function creates its own WIC factory, so they run on any thread that
//! has COM initialised.

use windows::core::{Interface, Result, GUID};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{
    CoCreateInstance, IStream, CLSCTX_INPROC_SERVER, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

/// Top-down rows of BGRA pixels.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

fn factory() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// Runs `f` on the first frame of an encoded image (PNG, BMP, ...).
fn with_frame<T>(bytes: &[u8], f: impl FnOnce(&IWICImagingFactory, &IWICBitmapSource) -> Result<T>) -> Result<T> {
    unsafe {
        let factory = factory()?;
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        f(&factory, &frame.cast()?)
    }
}

fn to_bgra(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> Result<Pixels> {
    unsafe {
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            source,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut width, mut height) = (0, 0);
        converter.GetSize(&mut width, &mut height)?;
        let stride = width * 4;
        let mut bgra = vec![0u8; (stride * height) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut bgra)?;
        Ok(Pixels { width, height, bgra })
    }
}

/// Width and height of an encoded image.
pub fn size(bytes: &[u8]) -> Result<(u32, u32)> {
    with_frame(bytes, |_, frame| unsafe {
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        Ok((w, h))
    })
}

/// Decodes an encoded image to BGRA pixels.
pub fn decode(bytes: &[u8]) -> Result<Pixels> {
    with_frame(bytes, to_bgra)
}

/// A copy that fits in `max_w` x `max_h`, never enlarged.
pub fn thumbnail(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Pixels> {
    with_frame(bytes, |factory, frame| unsafe {
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        let scale = (max_w as f32 / w.max(1) as f32)
            .min(max_h as f32 / h.max(1) as f32)
            .min(1.0);
        let (tw, th) = (
            ((w as f32 * scale).round() as u32).max(1),
            ((h as f32 * scale).round() as u32).max(1),
        );
        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(frame, tw, th, WICBitmapInterpolationModeFant)?;
        to_bgra(factory, &scaler.cast()?)
    })
}

/// A clipboard bitmap (CF_DIB: a BITMAPINFO followed by the pixels) as PNG.
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    let bmp = dib_to_bmp(dib).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    with_frame(&bmp, |factory, frame| encode(factory, frame, &GUID_ContainerFormatPng))
}

/// BGRA pixels as PNG.
#[cfg(test)]
pub fn png_from_pixels(pixels: &Pixels) -> Result<Vec<u8>> {
    unsafe {
        let factory = factory()?;
        let bitmap = factory.CreateBitmapFromMemory(
            pixels.width,
            pixels.height,
            &GUID_WICPixelFormat32bppBGRA,
            pixels.width * 4,
            &pixels.bgra,
        )?;
        encode(&factory, &bitmap.cast()?, &GUID_ContainerFormatPng)
    }
}

fn encode(factory: &IWICImagingFactory, source: &IWICBitmapSource, container: &GUID) -> Result<Vec<u8>> {
    unsafe {
        let stream: IStream = SHCreateMemStream(None).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let encoder = factory.CreateEncoder(container, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut props = None;
        encoder.CreateNewFrame(&mut frame, &mut props)?;
        let frame = frame.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        frame.Initialize(props.as_ref())?;
        frame.WriteSource(source, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        read_all(&stream)
    }
}

fn read_all(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut out = vec![0u8; stat.cbSize as usize];
        let mut read = 0u32;
        stream
            .Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut read))
            .ok()?;
        out.truncate(read as usize);
        Ok(out)
    }
}

/// A CF_DIB is a .bmp file without its 14-byte file header: add one, so WIC's
/// BMP decoder handles every bitmap layout (bit depths, palettes, masks).
fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |i: usize| dib.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u16_at = |i: usize| dib.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let header = u32_at(0)? as usize;
    if header < 12 || header > dib.len() {
        return None;
    }
    let (bits, compression, used) = if header == 12 {
        (u16_at(10)? as u32, 0, 0)
    } else {
        (u16_at(14)? as u32, u32_at(16)?, u32_at(32)?)
    };
    let entry = if header == 12 { 3 } else { 4 };
    let colours = if used > 0 {
        used
    } else if bits <= 8 {
        1 << bits
    } else {
        0
    } as usize;
    // BI_BITFIELDS (3) with a plain BITMAPINFOHEADER: three masks follow it.
    let masks = if header == 40 && compression == 3 { 12 } else { 0 };
    let offset = 14 + header + masks + colours * entry;
    let mut bmp = Vec::with_capacity(14 + dib.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&(offset as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    Some(bmp)
}

/// BGRA pixels as a CF_DIB: a bottom-up 32-bit BITMAPINFOHEADER bitmap.
pub fn pixels_to_dib(pixels: &Pixels) -> Vec<u8> {
    let stride = pixels.width as usize * 4;
    let mut dib = Vec::with_capacity(40 + pixels.bgra.len());
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(pixels.width as i32).to_le_bytes());
    dib.extend_from_slice(&(pixels.height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bits
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&(pixels.bgra.len() as u32).to_le_bytes());
    dib.extend_from_slice(&[0; 16]); // resolution, colours used, important
    for row in pixels.bgra.chunks_exact(stride).rev() {
        dib.extend_from_slice(row);
    }
    dib
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_round_trip() {
        unsafe {
            let _ =
                windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        // 3x2: red, green, blue / white, black, grey.
        let px = [
            0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 128, 128, 128, 255,
        ];
        let pixels = Pixels {
            width: 3,
            height: 2,
            bgra: px.to_vec(),
        };
        let png = dib_to_png(&pixels_to_dib(&pixels)).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert_eq!(size(&png).unwrap(), (3, 2));
        let back = decode(&png).unwrap();
        assert_eq!(back.bgra, pixels.bgra);
        let thumb = thumbnail(&png, 2, 2).unwrap();
        assert_eq!((thumb.width, thumb.height), (2, 1));
        assert_eq!(png_from_pixels(&back).map(|p| size(&p).unwrap()).unwrap(), (3, 2));
    }
}
