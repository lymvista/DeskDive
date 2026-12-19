// System input method (IME) bridge for the macOS command pill.
//
// The pill's content view IS this NSImageView subclass, so the same bitmap
// still renders the pill while the view also speaks NSTextInputClient.
// keyDown feeds interpretKeyEvents:, which lets the active input method
// (Pinyin, Sogou, Japanese IME, ...) compose and commit text. Draft and
// composition previews are queued as full snapshots for Rust to drain, so
// replacement ranges and UTF-16 offsets stay consistent across the bridge.
#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>

enum {
    DD_INPUT_NONE = 0,
    // Full committed draft snapshot (UTF-8).
    DD_INPUT_DRAFT = 1,
    // Composition preview snapshot; empty clears the preview.
    DD_INPUT_MARKED = 2,
    DD_INPUT_ENTER = 3,
    DD_INPUT_ESCAPE = 4,
};

void dd_input_view_set_window_focus(void *handle);

@interface DDInputEvent : NSObject
@property(nonatomic) int32_t kind;
@property(nonatomic, copy) NSString *text;
@end
@implementation DDInputEvent
@end

@interface DDInputView : NSImageView <NSTextInputClient>
@property(nonatomic) BOOL editing;
@property(nonatomic, strong) NSMutableString *draft;
@property(nonatomic, copy) NSString *markedText;
@property(nonatomic) NSRange markedSelectedRange;
@property(nonatomic) BOOL composingAtKeyDown;
@property(nonatomic, strong) NSMutableArray<DDInputEvent *> *queue;
@property(nonatomic, copy) NSString *lastPopped;
@property(nonatomic, strong) NSTextInputContext *imeContext;
@property(nonatomic) BOOL hasCaret;
@property(nonatomic) CGFloat caretX;
@property(nonatomic) CGFloat caretY;
@property(nonatomic) CGFloat caretHeight;
@end

@implementation DDInputView

- (instancetype)initWithFrame:(NSRect)frame {
    if ((self = [super initWithFrame:frame])) {
        _draft = [NSMutableString string];
        _markedText = @"";
        _markedSelectedRange = NSMakeRange(0, 0);
        _queue = [NSMutableArray array];
    }
    return self;
}

// NSView returns nil unless the view is editable. The pill is not an image
// editor, but it does implement NSTextInputClient, so own the context here.
// AppKit activates it when the view becomes first responder.
- (NSTextInputContext *)inputContext {
    if (!self.imeContext) {
        self.imeContext = [[NSTextInputContext alloc] initWithClient:self];
    }
    return self.imeContext;
}

- (BOOL)acceptsFirstResponder {
    return YES;
}

- (void)push:(int32_t)kind text:(NSString *)text {
    DDInputEvent *event = [DDInputEvent new];
    event.kind = kind;
    event.text = text ?: @"";
    [self.queue addObject:event];
}

- (void)emitDraft {
    [self push:DD_INPUT_DRAFT text:self.draft];
}

- (void)emitMarked {
    [self push:DD_INPUT_MARKED text:self.markedText ?: @""];
}

- (NSString *)documentText {
    return [self.draft stringByAppendingString:self.markedText ?: @""];
}

- (NSRange)markedRangeInternal {
    if (self.markedText.length > 0) {
        return NSMakeRange(self.draft.length, self.markedText.length);
    }
    return NSMakeRange(NSNotFound, 0);
}

static NSRange dd_clamp_range(NSRange range, NSUInteger length) {
    if (range.location == NSNotFound || range.location > length) {
        return NSMakeRange(length, 0);
    }
    NSUInteger maxLength = length - range.location;
    return NSMakeRange(range.location, MIN(range.length, maxLength));
}

- (void)commitMarkedText {
    if (self.markedText.length == 0) return;
    [self.draft appendString:self.markedText];
    self.markedText = @"";
    self.markedSelectedRange = NSMakeRange(0, 0);
    [self emitDraft];
    [self emitMarked];
}

- (void)keyDown:(NSEvent *)event {
    if (!self.editing) return;
    self.composingAtKeyDown = self.markedText.length > 0;
    [self interpretKeyEvents:@[event]];
    self.composingAtKeyDown = NO;
}

// MARK: NSTextInputClient

- (void)insertText:(id)string replacementRange:(NSRange)replacementRange {
    NSString *text = [string isKindOfClass:[NSAttributedString class]]
        ? [(NSAttributedString *)string string]
        : (NSString *)string;
    text = text ?: @"";
    NSString *doc = [self documentText];
    NSRange range;
    if (replacementRange.location != NSNotFound) {
        range = dd_clamp_range(replacementRange, doc.length);
    } else if (self.markedText.length > 0) {
        range = self.markedRangeInternal;
    } else {
        range = NSMakeRange(doc.length, 0);
    }
    NSString *prefix = [doc substringToIndex:range.location];
    NSString *suffix = [doc substringFromIndex:range.location + range.length];
    NSString *next = [[prefix stringByAppendingString:text] stringByAppendingString:suffix];
    BOOL draftChanged = ![next isEqualToString:self.draft];
    BOOL hadMarked = self.markedText.length > 0;
    self.draft = [next mutableCopy];
    self.markedText = @"";
    self.markedSelectedRange = NSMakeRange(0, 0);
    if (draftChanged) [self emitDraft];
    if (hadMarked) [self emitMarked];
}

- (void)setMarkedText:(id)string
        selectedRange:(NSRange)selectedRange
     replacementRange:(NSRange)replacementRange {
    NSString *text = [string isKindOfClass:[NSAttributedString class]]
        ? [(NSAttributedString *)string string]
        : (NSString *)string;
    text = text ?: @"";
    NSString *nextMarked;
    BOOL draftChanged = NO;
    NSUInteger insertedAt = 0;
    if (self.markedText.length > 0) {
        // A marked span always sits at the end of the single-line draft.
        // replacementRange is relative to the start of that span; NSNotFound
        // replaces the whole composition. Surrounding marked text stays marked.
        NSRange span = NSMakeRange(0, self.markedText.length);
        NSRange range = replacementRange.location == NSNotFound
            ? span
            : dd_clamp_range(replacementRange, span.length);
        insertedAt = range.location;
        NSString *prefix = [self.markedText substringToIndex:range.location];
        NSString *suffix =
            [self.markedText substringFromIndex:range.location + range.length];
        nextMarked = [[prefix stringByAppendingString:text] stringByAppendingString:suffix];
    } else {
        // No composition yet: replacementRange (if any) addresses the
        // committed document; NSNotFound inserts at the caret at the end.
        NSRange doc = NSMakeRange(0, self.draft.length);
        NSRange range = replacementRange.location == NSNotFound
            ? NSMakeRange(doc.length, 0)
            : dd_clamp_range(replacementRange, doc.length);
        if (range.length > 0) {
            NSString *prefix = [self.draft substringToIndex:range.location];
            NSString *suffix = [self.draft substringFromIndex:range.location + range.length];
            self.draft = [[prefix stringByAppendingString:suffix] mutableCopy];
            draftChanged = YES;
        }
        nextMarked = text;
    }
    BOOL markedChanged = ![nextMarked isEqualToString:self.markedText];
    self.markedText = nextMarked;
    // Selection is relative to the inserted string and updates even when the
    // composition text is unchanged.
    NSUInteger location = MIN(selectedRange.location, text.length);
    NSUInteger length = MIN(selectedRange.length, text.length - location);
    self.markedSelectedRange = NSMakeRange(insertedAt + location, length);
    if (draftChanged) [self emitDraft];
    if (markedChanged) [self emitMarked];
}

- (void)unmarkText {
    // Unmarking turns the marked text into ordinary committed text.
    [self commitMarkedText];
}

- (BOOL)hasMarkedText {
    return self.markedText.length > 0;
}

- (NSRange)markedRange {
    return [self markedRangeInternal];
}

- (NSRange)selectedRange {
    if (self.markedText.length > 0) {
        return NSMakeRange(self.draft.length + self.markedSelectedRange.location,
                           self.markedSelectedRange.length);
    }
    return NSMakeRange(self.draft.length, 0);
}

- (NSAttributedString *)attributedSubstringForProposedRange:(NSRange)range
                                                actualRange:(NSRangePointer)actualRange {
    NSString *doc = [self documentText];
    if (range.location == NSNotFound || range.location > doc.length) {
        if (actualRange) *actualRange = NSMakeRange(NSNotFound, 0);
        return nil;
    }
    NSRange actual = dd_clamp_range(range, doc.length);
    if (actualRange) *actualRange = actual;
    return [[NSAttributedString alloc] initWithString:[doc substringWithRange:actual]];
}

- (NSArray<NSAttributedStringKey> *)validAttributesForMarkedText {
    return @[];
}

- (NSRect)firstRectForCharacterRange:(NSRange)range
                         actualRange:(NSRangePointer)actualRange {
    // The returned rect is always the end caret, so report the insertion
    // point it corresponds to instead of echoing the requested range.
    if (actualRange) *actualRange = NSMakeRange([self documentText].length, 0);
    NSWindow *window = self.window;
    NSRect frame = window ? window.frame : NSZeroRect;
    if (!self.hasCaret) {
        return NSMakeRect(frame.origin.x + 16.0, frame.origin.y + 4.0, 1.0,
                          MAX(frame.size.height - 8.0, 1.0));
    }
    return NSMakeRect(frame.origin.x + self.caretX, frame.origin.y + self.caretY, 1.0,
                      MAX(self.caretHeight, 1.0));
}

- (NSUInteger)characterIndexForPoint:(NSPoint)point {
    return [self documentText].length;
}

- (void)doCommandBySelector:(SEL)selector {
    if (selector == @selector(insertNewline:) ||
        selector == @selector(insertNewlineIgnoringFieldEditor:) ||
        selector == @selector(insertLineBreak:)) {
        // A Return that enters while composition is active belongs to the
        // input method: it commits the composition (possibly the IME already
        // called insertText:) and must never submit the draft.
        if (self.composingAtKeyDown || self.markedText.length > 0) {
            [self commitMarkedText];
            return;
        }
        [self push:DD_INPUT_ENTER text:@""];
        return;
    }
    if (selector == @selector(deleteBackward:)) {
        if (self.markedText.length == 0 && self.draft.length > 0) {
            NSRange composed =
                [self.draft rangeOfComposedCharacterSequenceAtIndex:self.draft.length - 1];
            [self.draft deleteCharactersInRange:composed];
            [self emitDraft];
        }
        return;
    }
    if (selector == @selector(deleteForward:)) {
        // The caret is always at the end of the draft; there is nothing to
        // delete to the right, and it must not erase the preceding character.
        return;
    }
    if (selector == @selector(cancelOperation:)) {
        if (self.markedText.length > 0) {
            self.markedText = @"";
            self.markedSelectedRange = NSMakeRange(0, 0);
            if (self.imeContext) [self.imeContext discardMarkedText];
            [self emitMarked];
        } else {
            [self push:DD_INPUT_ESCAPE text:@""];
        }
        return;
    }
    // Arrow keys / selection movement are not part of the single-line pill.
}

@end

void *dd_input_view_new(void) {
    DDInputView *view = [[DDInputView alloc] initWithFrame:NSMakeRect(0, 0, 1, 1)];
    return (__bridge_retained void *)view;
}

void dd_input_view_release(void *handle) {
    if (!handle) return;
    DDInputView *view = (__bridge_transfer DDInputView *)handle;
    (void)view;
}


void dd_input_view_set_caret(void *handle, bool present, double x, double yFromBottom, double height) {
    if (!handle) return;
    DDInputView *view = (__bridge DDInputView *)handle;
    view.hasCaret = present;
    view.caretX = x;
    view.caretY = yFromBottom;
    view.caretHeight = height;
}

void dd_input_view_set_editing(void *handle, bool editing) {
    if (!handle) return;
    DDInputView *view = (__bridge DDInputView *)handle;
    if (view.editing == editing) return;
    view.editing = editing;
    if (editing) {
        dd_input_view_set_window_focus(handle);
    } else {
        if (view.markedText.length > 0) {
            view.markedText = @"";
            if (view.imeContext) [view.imeContext discardMarkedText];
        }
        view.markedSelectedRange = NSMakeRange(0, 0);
        view.draft = [NSMutableString string];
        view.hasCaret = NO;
        [view.queue removeAllObjects];
        if (view.window) [view.window makeFirstResponder:nil];
    }
}

void dd_input_view_set_draft(void *handle, const char *utf8) {
    if (!handle) return;
    DDInputView *view = (__bridge DDInputView *)handle;
    NSString *text = utf8 ? [NSString stringWithUTF8String:utf8] : @"";
    if (![view.draft isEqualToString:text]) {
        view.draft = [NSMutableString stringWithString:text ?: @""];
    }
}

void dd_input_view_set_window_focus(void *handle) {
    if (!handle) return;
    DDInputView *view = (__bridge DDInputView *)handle;
    if (!view.editing) return;
    // The non-activating panel becomes key on its own; activating the app
    // would steal focus from the app DeskDive is about to drive.
    if (view.window) {
        [view.window makeKeyWindow];
        [view.window makeFirstResponder:view];
    }
}

int32_t dd_input_view_pop_event(void *handle, const char **text) {
    if (text) *text = "";
    if (!handle) return DD_INPUT_NONE;
    DDInputView *view = (__bridge DDInputView *)handle;
    if (view.queue.count == 0) return DD_INPUT_NONE;
    DDInputEvent *event = view.queue.firstObject;
    [view.queue removeObjectAtIndex:0];
    view.lastPopped = event.text;
    if (text) *text = view.lastPopped.UTF8String;
    return event.kind;
}
