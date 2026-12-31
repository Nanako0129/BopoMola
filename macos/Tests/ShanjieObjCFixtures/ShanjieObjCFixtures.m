#import "ShanjieObjCFixtures.h"

static void throwNamed(NSExceptionName name, NSString *secret);

@implementation SJFException
static NSInteger privateReads = 0;
+ (NSInteger)privateReads { return privateReads; }
+ (void)setPrivateReads:(NSInteger)n { privateReads = n; }
+ (NSInteger)privateReadsOfAThrow {
    NSInteger before = privateReads;
    @try {
        throwNamed(NSGenericException, @"");
    } @catch (NSException *e) {
    }
    return privateReads - before;
}
- (NSString *)reason { privateReads++; return super.reason; }
- (NSDictionary *)userInfo { privateReads++; return super.userInfo; }
- (NSString *)description { privateReads++; return super.description; }
@end

static void throwNamed(NSExceptionName name, NSString *secret) {
    @throw [[SJFException alloc] initWithName:name reason:secret userInfo:@{@"secret": secret}];
}

@implementation SJFClient {
    NSMutableArray<NSString *> *_calls;
}

- (instancetype)init {
    if ((self = [super init])) {
        _calls = [NSMutableArray array];
        _secret = @"";
        _bundle = @"";
        _substring = [[NSAttributedString alloc] init];
        _object = [[NSObject alloc] init];
    }
    return self;
}

- (NSArray<NSString *> *)calls { return [_calls copy]; }

- (void)received:(SEL)call {
    [_calls addObject:NSStringFromSelector(call)];
    if (_raises) throwNamed(_raises, _secret);
}

- (void)insertText:(id)string replacementRange:(NSRange)replacementRange {
    _text = string;
    _replacement = replacementRange;
    [self received:_cmd];
}

- (void)setMarkedText:(id)string selectionRange:(NSRange)selectionRange replacementRange:(NSRange)replacementRange {
    _text = string;
    _selection = selectionRange;
    _replacement = replacementRange;
    [self received:_cmd];
}

- (NSRange)selectedRange { [self received:_cmd]; return _selected; }
- (NSRange)markedRange { [self received:_cmd]; return _marked; }

- (NSAttributedString *)attributedSubstringFromRange:(NSRange)range {
    _range = range;
    [self received:_cmd];
    return _substring;
}

- (NSDictionary *)attributesForCharacterIndex:(NSUInteger)index lineHeightRectangle:(NSRect *)lineRect {
    _index = index;
    if (!_leavesRect) *lineRect = _rect;
    if (index < _raisesFromIndex) {
        [_calls addObject:NSStringFromSelector(_cmd)];
    } else {
        [self received:_cmd];
    }
    return @{};
}

- (NSString *)bundleIdentifier { [self received:_cmd]; return _bundle; }
- (CGWindowLevel)windowLevel { [self received:_cmd]; return _level; }
- (NSObject *)answer { [self received:_cmd]; return _object; }

// The rest of the protocol, which the input method does not use.
- (NSInteger)length { return 0; }
- (NSInteger)characterIndexForPoint:(NSPoint)point tracking:(IMKLocationToOffsetMappingMode)mappingMode inMarkedRange:(BOOL *)inMarkedRange { return NSNotFound; }
- (NSArray *)validAttributesForMarkedText { return @[]; }
- (void)overrideKeyboardWithKeyboardNamed:(NSString *)keyboardUniqueName {}
- (void)selectInputMode:(NSString *)modeIdentifier {}
- (BOOL)supportsUnicode { return YES; }
- (BOOL)supportsProperty:(TSMDocumentPropertyTag)property { return NO; }
- (NSString *)uniqueClientIdentifierString { return @""; }
- (NSString *)stringFromRange:(NSRange)range actualRange:(NSRangePointer)actualRange { return @""; }
- (NSRect)firstRectForCharacterRange:(NSRange)aRange actualRange:(NSRangePointer)actualRange { return NSZeroRect; }
@end

@implementation SJFController
- (id<IMKTextInput, NSObject>)client {
    if (_raises) throwNamed(_raises, @"");
    return _answer;
}
@end

void SJFRaiseWhileHolding(NS_NOESCAPE void (^made)(NSObject *object)) {
    @try {
        NSObject *held = [[NSObject alloc] init];
        made(held);
        throwNamed(NSGenericException, @"");
        made(held);  // so that `held` is still needed when the exception passes
    } @catch (NSException *e) {
    }
}
