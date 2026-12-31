#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <InputMethodKit/InputMethodKit.h>

// For ShanjieObjCTests only: Swift can neither raise nor catch an Objective-C exception.

NS_ASSUME_NONNULL_BEGIN

/// Counts the reads of its reason, userInfo and description. The system reads some of them itself when an exception is thrown.
@interface SJFException : NSException
@property (class) NSInteger privateReads;
/// The reads one throw costs when the @catch does nothing.
+ (NSInteger)privateReadsOfAThrow;
@end

/// A text client that answers with the values set here, or raises `raises` from every call.
@interface SJFClient : NSObject <IMKTextInput>
/// The exception every call raises, `nil` for none. A new `SJFException` is made for each: `secret` is its reason and in its userInfo.
@property (nullable, copy) NSExceptionName raises;
@property (copy) NSString *secret;
/// The line rectangle is refused only for this index and the ones after it.
@property NSUInteger raisesFromIndex;
/// The calls received, by selector.
@property (readonly) NSArray<NSString *> *calls;
/// Everything passed to the last call that takes arguments.
@property (nullable, strong) id text;
@property NSRange selection;
@property NSRange replacement;
@property NSRange range;
@property NSUInteger index;

@property (copy) NSString *bundle;
@property NSRange selected;
@property NSRange marked;
@property (strong) NSAttributedString *substring;
/// Written into the caller's rectangle, before raising too; not written when `leavesRect`.
@property NSRect rect;
@property BOOL leavesRect;
@property CGWindowLevel level;
@property (strong) NSObject *object;
/// Returns `object`, not handed over.
- (NSObject *)answer;
@end

/// A controller without a server, whose client is `answer`.
@interface SJFController : IMKInputController
@property (nullable, strong) SJFClient *answer;
@property (nullable, copy) NSExceptionName raises;
@end

/// Makes an object inside a @try, hands it to `made`, and raises while the block still holds it. Built with the same C settings as ShanjieObjC.
FOUNDATION_EXPORT void SJFRaiseWhileHolding(NS_NOESCAPE void (^made)(NSObject *object));

NS_ASSUME_NONNULL_END
