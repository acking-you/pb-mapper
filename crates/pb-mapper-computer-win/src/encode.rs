//! Screenshots as PNG or JPEG, small enough for one reply.

use pb_mapper_computer_backend::MAX_IMAGE;
use pb_mapper_computer_proto::Failure;

/// RGBA pixels as `format`, falling back to JPEG, then a lower quality, when
/// a PNG would not fit in one reply.
pub(crate) fn encode_rgba(
    image: &image::RgbaImage,
    format: pb_mapper_computer_proto::ImageFormat,
    quality: u8,
) -> Result<(pb_mapper_computer_proto::ImageFormat, Vec<u8>), Failure> {
    use image::ImageEncoder;
    use pb_mapper_computer_proto::ImageFormat;
    let encoded =
        |format: ImageFormat, quality: u8| -> Result<Vec<u8>, Failure> {
            let mut bytes = Vec::new();
            let (width, height) = image.dimensions();
            match format {
                ImageFormat::Png => image::codecs::png::PngEncoder::new(&mut bytes).write_image(
                    image.as_raw(),
                    width,
                    height,
                    image::ExtendedColorType::Rgba8,
                ),
                ImageFormat::Jpeg => {
                    // JPEG has no alpha.
                    let rgb = image::DynamicImage::ImageRgba8(image.clone()).to_rgb8();
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
                        .write_image(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                }
            }
            .map_err(|e| Failure::failed(format!("cannot encode the screenshot: {e}")))?;
            Ok(bytes)
        };
    let first = encoded(format, quality)?;
    if first.len() <= MAX_IMAGE {
        return Ok((format, first));
    }
    for quality in [80, 60] {
        let jpeg = encoded(ImageFormat::Jpeg, quality)?;
        if jpeg.len() <= MAX_IMAGE {
            return Ok((ImageFormat::Jpeg, jpeg));
        }
    }
    Err(Failure::failed(
        "the screenshot does not fit in a reply even as JPEG",
    ))
}
