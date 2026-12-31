#import "ShanjieObjC.h"

#import <stdatomic.h>

// Built with -fobjc-arc-exceptions (Package.swift): without it ARC does not release what a @try block holds when an exception leaves it.

static _Atomic(SJRaiseHandler) raiseHandler = NULL;

void SJSetRaiseHandler(SJRaiseHandler handler) {
    atomic_store(&raiseHandler, handler);
}

/// Only the name: never `reason`, `userInfo` or `description` (docs/spec/macos-shell.md §6.1).
static void report(NSException *e, const char *call) {
    SJRaiseHandler handler = atomic_load(&raiseHandler);
    // An exception can be made without a name; the handler's parameter is not optional.
    if (handler) handler(e.name ?: @"unnamed", call);
}

static const NSRect untouchedRect = {{0, 0}, {16, 16}};

SJClient SJControllerClient(IMKInputController *controller) {
    @try {
        return [controller client];
    } @catch (NSException *e) {
        report(e, __func__);
        return nil;
    }
}

NSString *SJBundleIdentifier(SJClient client) {
    @try {
        return [client bundleIdentifier];
    } @catch (NSException *e) {
        report(e, __func__);
        return nil;
    }
}

BOOL SJInsertText(SJClient client, NSString *text, NSRange replacement) {
    @try {
        [client insertText:text replacementRange:replacement];
        return YES;
    } @catch (NSException *e) {
        report(e, __func__);
        return NO;
    }
}

BOOL SJSetMarkedText(SJClient client, NSAttributedString *text, NSRange selection, NSRange replacement) {
    @try {
        [client setMarkedText:text selectionRange:selection replacementRange:replacement];
        return YES;
    } @catch (NSException *e) {
        report(e, __func__);
        return NO;
    }
}

NSRange SJSelectedRange(SJClient client) {
    @try {
        return [client selectedRange];
    } @catch (NSException *e) {
        report(e, __func__);
        return NSMakeRange(NSNotFound, 0);
    }
}

BOOL SJMarkedRange(SJClient client, NSRange *range) {
    @try {
        NSRange answer = [client markedRange];
        if (range) *range = answer;
        return YES;
    } @catch (NSException *e) {
        report(e, __func__);
        if (range) *range = NSMakeRange(NSNotFound, 0);
        return NO;
    }
}

NSAttributedString *SJAttributedSubstring(SJClient client, NSRange range) {
    @try {
        return [client attributedSubstringFromRange:range];
    } @catch (NSException *e) {
        report(e, __func__);
        return nil;
    }
}

NSRect SJLineHeightRect(SJClient client, NSUInteger index, BOOL *raised) {
    if (raised) *raised = NO;
    @try {
        NSRect rect = untouchedRect;
        [client attributesForCharacterIndex:index lineHeightRectangle:&rect];
        return rect;
    } @catch (NSException *e) {
        report(e, __func__);
        if (raised) *raised = YES;
        return untouchedRect;
    }
}

BOOL SJWindowLevel(SJClient client, CGWindowLevel *level) {
    @try {
        CGWindowLevel answer = [client windowLevel];
        if (level) *level = answer;
        return YES;
    } @catch (NSException *e) {
        report(e, __func__);
        return NO;
    }
}

id SJPerformObject(NSObject *object, SEL selector) {
    @try {
        // ARC cannot see which method this is, so it takes the result as not handed over (+0) and retains it itself; the header says the
        // caller only passes such methods. When the method raises there is no result, so nothing to release.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Warc-performSelector-leaks"
        return [object performSelector:selector];
#pragma clang diagnostic pop
    } @catch (NSException *e) {
        report(e, __func__);
        return nil;
    }
}
