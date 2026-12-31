#include <avif/avif.h>

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t crop_x;
    uint32_t crop_y;
    uint32_t crop_width;
    uint32_t crop_height;
    uint8_t rotation;
    uint8_t mirror;
} RollingPinAvifInfo;

int rolling_pin_avif_matches(const uint8_t *bytes, size_t size) {
    avifROData data = {bytes, size};
    return avifPeekCompatibleFileType(&data);
}

avifDecoder *rolling_pin_avif_open(const uint8_t *bytes, size_t size,
                                  uint32_t max_pixels, uint32_t max_dimension,
                                  RollingPinAvifInfo *info) {
    avifDecoder *decoder = avifDecoderCreate();
    if (!decoder) {
        return NULL;
    }
    decoder->codecChoice = AVIF_CODEC_CHOICE_DAV1D;
    decoder->maxThreads = 1;
    decoder->imageSizeLimit = max_pixels;
    decoder->imageDimensionLimit = max_dimension;
    decoder->ignoreExif = AVIF_TRUE;
    decoder->ignoreXMP = AVIF_TRUE;
    // The destination must approve the frame size before AV1 decoding.
    if (avifDecoderSetIOMemory(decoder, bytes, size) != AVIF_RESULT_OK ||
        avifDecoderParse(decoder) != AVIF_RESULT_OK) {
        avifDecoderDestroy(decoder);
        return NULL;
    }

    const avifImage *image = decoder->image;
    avifCropRect crop = {0, 0, image->width, image->height};
    avifDiagnostics diagnostics = {0};
    if ((image->transformFlags & AVIF_TRANSFORM_CLAP) &&
        !avifCropRectFromCleanApertureBox(&crop, &image->clap, image->width,
                                         image->height, &diagnostics)) {
        avifDecoderDestroy(decoder);
        return NULL;
    }
    *info = (RollingPinAvifInfo){
        .width = image->width,
        .height = image->height,
        .crop_x = crop.x,
        .crop_y = crop.y,
        .crop_width = crop.width,
        .crop_height = crop.height,
        .rotation = (image->transformFlags & AVIF_TRANSFORM_IROT) ? image->irot.angle : 0,
        .mirror = (image->transformFlags & AVIF_TRANSFORM_IMIR) ? image->imir.axis + 1 : 0,
    };
    return decoder;
}

int rolling_pin_avif_rgba(avifDecoder *decoder, uint8_t *pixels, size_t size) {
    const uint32_t width = decoder->image->width;
    const uint32_t height = decoder->image->height;
    if (avifDecoderNextImage(decoder) != AVIF_RESULT_OK ||
        decoder->image->width != width || decoder->image->height != height) {
        return 0;
    }
    avifRGBImage rgba;
    avifRGBImageSetDefaults(&rgba, decoder->image);
    if (!rgba.width || !rgba.height || rgba.width > UINT32_MAX / 4 ||
        size / rgba.height / 4 < rgba.width) {
        return 0;
    }
    rgba.depth = 8;
    rgba.format = AVIF_RGB_FORMAT_RGBA;
    rgba.pixels = pixels;
    rgba.rowBytes = rgba.width * 4;
    return avifImageYUVToRGB(decoder->image, &rgba) == AVIF_RESULT_OK;
}
