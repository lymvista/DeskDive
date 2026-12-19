// Test fixture for the macOS IME bridge: includes the production input.m and
// exposes small helpers so Rust tests can drive NSTextInputClient without a
// live input method.
#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

// Link a private copy of the production bridge with renamed symbols so the
// test binary does not duplicate the library's own copy.
#define DDInputEvent DDFixtureInputEvent
#define DDInputView DDFixtureInputView
#define dd_input_view_new dd_fixture_internal_view_new
#define dd_input_view_release dd_fixture_internal_view_release
#define dd_input_view_set_caret dd_fixture_view_set_caret
#define dd_input_view_set_editing dd_fixture_view_set_editing
#define dd_input_view_set_draft dd_fixture_view_set_draft
#define dd_input_view_set_window_focus dd_fixture_view_set_window_focus
#define dd_input_view_pop_event dd_fixture_view_pop_event
#include "../../src/overlay/macos/input.m"

// Tests run on worker threads while AppKit windows may only be created on the
// process main thread. Build a small pool of hidden windows in the image
// loader constructor (main thread), then attach one view per window per test.
#define DD_FIXTURE_WINDOWS 32
static NSWindow *dd_fixture_windows[DD_FIXTURE_WINDOWS];
static bool dd_fixture_busy[DD_FIXTURE_WINDOWS];
static NSView *dd_fixture_placeholder;
static pthread_mutex_t dd_fixture_lock = PTHREAD_MUTEX_INITIALIZER;

__attribute__((constructor)) static void dd_fixture_init(void) {
    @autoreleasepool {
        if (pthread_main_np() == 0) return;
        NSApplication *app = [NSApplication sharedApplication];
        [app setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [app finishLaunching];
        dd_fixture_placeholder = [[NSView alloc] initWithFrame:NSMakeRect(0, 0, 1, 1)];
        for (int i = 0; i < DD_FIXTURE_WINDOWS; i++) {
            dd_fixture_windows[i] = [[NSWindow alloc]
                initWithContentRect:NSMakeRect(-20000, -20000, 120, 40)
                          styleMask:NSWindowStyleMaskBorderless
                            backing:NSBackingStoreBuffered
                              defer:NO];
            [dd_fixture_windows[i] setReleasedWhenClosed:NO];
            [dd_fixture_windows[i] setContentView:dd_fixture_placeholder];
        }
    }
}

// Production keyDown: methods stay intact; only interpretKeyEvents: is
// replaced so tests can script the IME callbacks a real input method makes.
@interface DDFixtureScriptedView : DDInputView
@property(nonatomic, copy) NSArray<NSString *> *script;
@end

@implementation DDFixtureScriptedView

- (void)interpretKeyEvents:(NSArray<NSEvent *> *)eventArray {
    (void)eventArray;
    for (NSString *step in self.script) {
        if ([step hasPrefix:@"insert:"]) {
            [self insertText:[step substringFromIndex:7]
             replacementRange:NSMakeRange(NSNotFound, 0)];
        } else if ([step isEqualToString:@"newline"]) {
            [self doCommandBySelector:@selector(insertNewline:)];
        } else if ([step isEqualToString:@"cancel"]) {
            [self doCommandBySelector:@selector(cancelOperation:)];
        }
    }
}

@end

static NSString *dd_fixture_text(const char *utf8) {
    return utf8 ? [NSString stringWithUTF8String:utf8] : @"";
}

void *dd_fixture_view_new(void) {
    NSWindow *window = nil;
    pthread_mutex_lock(&dd_fixture_lock);
    for (int i = 0; i < DD_FIXTURE_WINDOWS; i++) {
        if (!dd_fixture_busy[i]) {
            dd_fixture_busy[i] = true;
            window = dd_fixture_windows[i];
            break;
        }
    }
    pthread_mutex_unlock(&dd_fixture_lock);
    if (!window) return NULL;
    DDFixtureScriptedView *view =
        [[DDFixtureScriptedView alloc] initWithFrame:NSMakeRect(0, 0, 120, 40)];
    view.script = @[];
    pthread_mutex_lock(&dd_fixture_lock);
    [window setContentView:view];
    [window makeFirstResponder:view];
    pthread_mutex_unlock(&dd_fixture_lock);
    return (__bridge_retained void *)view;
}

void dd_fixture_view_release(void *handle) {
    if (!handle) return;
    @autoreleasepool {
        DDFixtureScriptedView *view = (__bridge_transfer DDFixtureScriptedView *)handle;
        NSWindow *window = view.window;
        pthread_mutex_lock(&dd_fixture_lock);
        if (window) {
            [window makeFirstResponder:nil];
            [window setContentView:dd_fixture_placeholder];
            for (int i = 0; i < DD_FIXTURE_WINDOWS; i++) {
                if (dd_fixture_windows[i] == window) {
                    dd_fixture_busy[i] = false;
                    break;
                }
            }
        }
        pthread_mutex_unlock(&dd_fixture_lock);
    }
}

void dd_fixture_set_script(void *view, const char *utf8) {
    DDFixtureScriptedView *v = (__bridge DDFixtureScriptedView *)view;
    if (!utf8 || !*utf8) {
        v.script = @[];
        return;
    }
    v.script = [dd_fixture_text(utf8) componentsSeparatedByString:@"\n"];
}

void dd_fixture_key(void *view, const char *chars, unsigned short key_code) {
    NSWindow *window = [(__bridge NSView *)view window];
    if (!window) return;
    NSString *text = dd_fixture_text(chars);
    NSEvent *event = [NSEvent keyEventWithType:NSEventTypeKeyDown
                                      location:NSZeroPoint
                                 modifierFlags:0
                                     timestamp:0
                                  windowNumber:[window windowNumber]
                                       context:nil
                                    characters:text
                   charactersIgnoringModifiers:text
                                     isARepeat:NO
                                       keyCode:key_code];
    [window sendEvent:event];
}

void dd_fixture_insert(void *view, const char *utf8, size_t location, size_t length) {
    DDInputView *v = (__bridge DDInputView *)view;
    NSRange range = location == SIZE_MAX ? NSMakeRange(NSNotFound, 0)
                                         : NSMakeRange(location, length);
    [v insertText:dd_fixture_text(utf8) replacementRange:range];
}

void dd_fixture_mark(void *view, const char *utf8, size_t sel_location, size_t sel_length,
                     size_t rep_location, size_t rep_length) {
    DDInputView *v = (__bridge DDInputView *)view;
    NSRange replacement = rep_location == SIZE_MAX ? NSMakeRange(NSNotFound, 0)
                                                   : NSMakeRange(rep_location, rep_length);
    [v setMarkedText:dd_fixture_text(utf8)
       selectedRange:NSMakeRange(sel_location, sel_length)
    replacementRange:replacement];
}

void dd_fixture_unmark(void *view) {
    [(__bridge DDInputView *)view unmarkText];
}

void dd_fixture_command(void *view, const char *selector) {
    DDInputView *v = (__bridge DDInputView *)view;
    [v doCommandBySelector:NSSelectorFromString(dd_fixture_text(selector))];
}

void dd_fixture_set_caret(void *view, bool present, double x, double y, double height) {
    dd_input_view_set_caret(view, present, x, y, height);
}

bool dd_fixture_has_marked(void *view) {
    return [(__bridge DDInputView *)view hasMarkedText];
}

void dd_fixture_marked_range(void *view, long *location, long *length) {
    NSRange range = [(__bridge DDInputView *)view markedRange];
    if (location) *location = range.location == NSNotFound ? -1 : (long)range.location;
    if (length) *length = (long)range.length;
}

void dd_fixture_substring(void *view, long location, long length, char *out, size_t out_size,
                          long *actual_location, long *actual_length) {
    DDInputView *v = (__bridge DDInputView *)view;
    NSRange actual = NSMakeRange(NSNotFound, 0);
    NSAttributedString *text =
        [v attributedSubstringForProposedRange:NSMakeRange(location, length) actualRange:&actual];
    if (actual_location) *actual_location = actual.location == NSNotFound ? -1 : (long)actual.location;
    if (actual_length) *actual_length = (long)actual.length;
    if (out && out_size > 0) {
        const char *utf8 = text ? text.string.UTF8String : "";
        strncpy(out, utf8 ? utf8 : "", out_size - 1);
        out[out_size - 1] = '\0';
    }
}

void dd_fixture_selected_range(void *view, long *location, long *length) {
    NSRange range = [(__bridge DDInputView *)view selectedRange];
    if (location) *location = (long)range.location;
    if (length) *length = (long)range.length;
}

void dd_fixture_first_rect(void *view, double *x, double *y, double *height) {
    DDInputView *v = (__bridge DDInputView *)view;
    NSRect r = [v firstRectForCharacterRange:NSMakeRange(0, 0) actualRange:NULL];
    if (x) *x = r.origin.x;
    if (y) *y = r.origin.y;
    if (height) *height = r.size.height;
}

void dd_fixture_window_frame(void *view, double *x, double *y, double *width, double *height) {
    NSWindow *window = [(__bridge NSView *)view window];
    NSRect frame = window ? window.frame : NSZeroRect;
    if (x) *x = frame.origin.x;
    if (y) *y = frame.origin.y;
    if (width) *width = frame.size.width;
    if (height) *height = frame.size.height;
}

void dd_fixture_first_rect_actual(void *view, long location, long length,
                                  long *actual_location, long *actual_length) {
    DDInputView *v = (__bridge DDInputView *)view;
    NSRange actual = NSMakeRange(NSNotFound, 0);
    [v firstRectForCharacterRange:NSMakeRange(location, length) actualRange:&actual];
    if (actual_location) *actual_location = actual.location == NSNotFound ? -1 : (long)actual.location;
    if (actual_length) *actual_length = (long)actual.length;
}

bool dd_fixture_is_editing(void *view) {
    return [(__bridge DDInputView *)view editing];
}

void dd_fixture_set_draft(void *view, const char *utf8) {
    dd_input_view_set_draft(view, utf8);
}

void dd_fixture_draft(void *view, char *out, size_t out_size) {
    NSString *draft = [(__bridge DDInputView *)view draft];
    const char *utf8 = draft ? draft.UTF8String : "";
    if (out && out_size > 0) {
        strncpy(out, utf8 ? utf8 : "", out_size - 1);
        out[out_size - 1] = '\0';
    }
}
