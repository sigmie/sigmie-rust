#include <avif/avif.h>
#include <gd.h>

int sigmie_avif_is_compatible(const uint8_t *input, size_t length)
{
    const avifROData data = {input, length};
    return avifPeekCompatibleFileType(&data);
}

int sigmie_avif_dimensions(const uint8_t *input, size_t length,
                           uint32_t max_pixels, uint32_t *width, uint32_t *height)
{
    avifDecoder *decoder = avifDecoderCreate();
    if (!decoder) {
        return 0;
    }

    // Match libgd's allowance for files from older libheif encoders.
    decoder->strictFlags &= ~AVIF_STRICT_PIXI_REQUIRED;
    decoder->imageSizeLimit = max_pixels;
    const int ok = avifDecoderSetIOMemory(decoder, input, length) == AVIF_RESULT_OK &&
                   avifDecoderParse(decoder) == AVIF_RESULT_OK;
    if (ok) {
        *width = decoder->image->width;
        *height = decoder->image->height;
    }

    avifDecoderDestroy(decoder);
    return ok;
}

int sigmie_gd_resize(gdImagePtr (*decode)(int, void *), const uint8_t *input,
                     int length, int source_width, int source_height,
                     int width, int height, void **jpeg)
{
    // These libgd decoders borrow the buffer through a read-only dynamic context.
    gdImagePtr source = decode(length, (void *)input);
    if (!source) {
        return 0;
    }
    if (gdImageSX(source) != source_width || gdImageSY(source) != source_height) {
        gdImageDestroy(source);
        return 0;
    }

    gdImagePtr target = gdImageCreateTrueColor(width, height);
    if (!target) {
        gdImageDestroy(source);
        return 0;
    }

    gdImageFilledRectangle(target, 0, 0, width, height, gdTrueColor(255, 255, 255));
    gdImageCopyResampled(target, source, 0, 0, 0, 0, width, height, source_width, source_height);
    gdImageDestroy(source);

    int size = 0;
    *jpeg = gdImageJpegPtr(target, &size, 60);
    gdImageDestroy(target);
    return size;
}
