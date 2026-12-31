#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <InputMethodKit/InputMethodKit.h>

// docs/spec/macos-shell.md §2.4: every message the input method sends to an IMK controller or its text client, one function each. A client
// call is IPC and can raise an Objective-C exception, which Swift cannot catch. Here the @try is in the same frame as the message, so no
// Swift frame is ever unwound. There is deliberately no function that runs a block or closure inside a @try: that would unwind the Swift
// frames of the closure, which skips their `defer`s and leaks what they hold.
//
// A function that caught an exception reports it once to the raise handler, returns the value given below and never repeats the message.

NS_ASSUME_NONNULL_BEGIN

typedef id<IMKTextInput, NSObject> SJClient;

/// Called for each exception caught: its name and the name of the function here that caught it (a string literal). Nothing else of the
/// exception is read: a reason or userInfo can hold the user's text.
typedef void (*SJRaiseHandler)(NSExceptionName name, const char *call);

/// Replaces the handler; `NULL` (the initial value) reports nothing. It runs on the thread that made the call and must not raise. Set once in
/// main.swift, before the IMK server exists; the pointer is atomic, so setting it later is safe too.
FOUNDATION_EXPORT void SJSetRaiseHandler(SJRaiseHandler _Nullable handler);

/// `nil` on an exception.
FOUNDATION_EXPORT SJClient _Nullable SJControllerClient(IMKInputController *controller);

/// `nil` on an exception.
FOUNDATION_EXPORT NSString *_Nullable SJBundleIdentifier(SJClient client);

/// `NO` on an exception. Never send the text again then: the client may have inserted it before the exception.
FOUNDATION_EXPORT BOOL SJInsertText(SJClient client, NSString *text, NSRange replacement);

/// `NO` on an exception.
FOUNDATION_EXPORT BOOL SJSetMarkedText(SJClient client, NSAttributedString *text, NSRange selection, NSRange replacement);

/// `{NSNotFound, 0}` on an exception.
FOUNDATION_EXPORT NSRange SJSelectedRange(SJClient client);

/// `NO` on an exception, with `*range` set to `{NSNotFound, 0}`. A client without marked text gives the same range and `YES`: only the result
/// tells "nothing is marked" from "not known".
FOUNDATION_EXPORT BOOL SJMarkedRange(SJClient client, NSRange *_Nullable range);

/// `nil` on an exception.
FOUNDATION_EXPORT NSAttributedString *_Nullable SJAttributedSubstring(SJClient client, NSRange range);

/// The line rectangle of `attributesForCharacterIndex:lineHeightRectangle:`. (0, 0, 16, 16) when the client leaves it untouched and on an
/// exception, whatever the client wrote before raising. `raised`, if given, is set either way.
FOUNDATION_EXPORT NSRect SJLineHeightRect(SJClient client, NSUInteger index, BOOL *_Nullable raised);

/// `NO` on an exception, with `*level` unchanged.
FOUNDATION_EXPORT BOOL SJWindowLevel(SJClient client, CGWindowLevel *_Nullable level);

/// `-performSelector:` for a method that takes no argument and returns an object it does not hand over (not `new…`, `copy…` and the like). The
/// caller checks that shape first. `nil` on an exception.
FOUNDATION_EXPORT id _Nullable SJPerformObject(NSObject *object, SEL selector);

NS_ASSUME_NONNULL_END
