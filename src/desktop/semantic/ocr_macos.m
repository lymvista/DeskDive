// Only the supervised, one-shot helper calls Vision. No screen or AX access.
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#import <Vision/Vision.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

typedef struct {
    const char *text;
    double x;
    double y;
    double width;
    double height;
} DDVisionRow;

static BOOL dd_append_vision_row(NSMutableArray *rows, BOOL *truncated, NSString *text, CGRect raw) {
    if (!text.length) return YES;
    NSCharacterSet *ws = [NSCharacterSet whitespaceAndNewlineCharacterSet];
    if (![text stringByTrimmingCharactersInSet:ws].length) return YES;
    if ([text rangeOfCharacterFromSet:[NSCharacterSet controlCharacterSet]].location != NSNotFound) {
        return YES;
    }
    if (!isfinite(raw.origin.x) || !isfinite(raw.origin.y) ||
        !isfinite(raw.size.width) || !isfinite(raw.size.height)) {
        return YES;
    }
    CGRect box = CGRectIntersection(raw, CGRectMake(0, 0, 1, 1));
    if (CGRectIsNull(box) || CGRectIsEmpty(box)) return YES;
    double x = box.origin.x, y = box.origin.y, w = box.size.width, h = box.size.height;
    if (!isfinite(x) || !isfinite(y) || !isfinite(w) || !isfinite(h)) return YES;
    if (x + w > 1.0) {
        w = 1.0 - x;
        if (x + w > 1.0) w = nextafter(w, 0.0);
    }
    if (y + h > 1.0) {
        h = 1.0 - y;
        if (y + h > 1.0) h = nextafter(h, 0.0);
    }
    if (!(0.0 <= x && x < x + w && x + w <= 1.0 && 0.0 <= y && y < y + h && y + h <= 1.0)) {
        return YES;
    }
    if (rows.count == 60) {
        *truncated = YES;
        return NO;
    }
    [rows addObject:@{@"text": text, @"bounds": @[@(x), @(y), @(w), @(h)]}];
    return YES;
}

static size_t dd_serialize_vision_rows(size_t width, size_t height, NSArray *rows, BOOL truncated,
                                       uint8_t *output, size_t capacity) {
    NSDictionary *result = @{@"width": @(width), @"height": @(height),
                             @"rows": rows, @"truncated": @(truncated)};
    NSData *bytes = [NSJSONSerialization dataWithJSONObject:result options:0 error:NULL];
    if (!bytes.length || bytes.length > capacity) return 0;
    memcpy(output, bytes.bytes, bytes.length);
    return bytes.length;
}

size_t dd_vision_encode_rows(size_t width, size_t height, const DDVisionRow *items, size_t count,
                             uint8_t *output, size_t capacity) {
    @autoreleasepool {
        NSMutableArray *rows = [NSMutableArray arrayWithCapacity:60];
        BOOL truncated = NO;
        for (size_t i = 0; i < count; ++i) {
            if (!items[i].text) continue;
            NSString *text = [NSString stringWithUTF8String:items[i].text];
            CGRect raw = CGRectMake(items[i].x, items[i].y, items[i].width, items[i].height);
            if (!dd_append_vision_row(rows, &truncated, text, raw)) break;
        }
        return dd_serialize_vision_rows(width, height, rows, truncated, output, capacity);
    }
}

size_t dd_vision_ocr(const uint8_t *jpeg, size_t length, uint8_t *output, size_t capacity) {
    @autoreleasepool {
        CGDataProviderRef data = CGDataProviderCreateWithData(NULL, jpeg, length, NULL);
        if (!data) return 0;
        CGImageRef image = CGImageCreateWithJPEGDataProvider(data, NULL, false,
                                                            kCGRenderingIntentDefault);
        CGDataProviderRelease(data);
        if (!image) return 0;
        size_t width = CGImageGetWidth(image), height = CGImageGetHeight(image);
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCGImage:image
                                                                               options:@{}];
        CGImageRelease(image);
        VNRecognizeTextRequest *request = [VNRecognizeTextRequest new];
        request.recognitionLevel = VNRequestTextRecognitionLevelFast;
        request.usesLanguageCorrection = NO;
        if (![handler performRequests:@[request] error:NULL]) return 0;

        NSMutableArray *rows = [NSMutableArray arrayWithCapacity:60];
        BOOL truncated = NO;
        for (VNRecognizedTextObservation *observation in request.results) {
            NSString *text = [observation topCandidates:1].firstObject.string;
            if (!dd_append_vision_row(rows, &truncated, text, observation.boundingBox)) break;
        }
        return dd_serialize_vision_rows(width, height, rows, truncated, output, capacity);
    }
}
