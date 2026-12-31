import AppKit
import ShanjieKit
import ShanjieObjC
import ShanjieObjCFixtures
import XCTest

/// docs/spec/macos-shell.md §2.4: each message to an IMK controller or client, answered and raising.
@MainActor
final class ShanjieObjCTests: XCTestCase {
    private struct Raise: Equatable {
        let name: String
        let call: String
    }

    /// The handler is a C function and cannot capture, so what it gets goes here.
    private static var raised: [Raise] = []

    private static let names: [NSExceptionName] = [.rangeException, .invalidArgumentException, .genericException]
    private static let notFound = NSRange(location: NSNotFound, length: 0)
    private static let untouched = NSRect(x: 0, y: 0, width: 16, height: 16)
    private static let answer = #selector(SJFClient.answer)
    private let secret = "secret-7f3a 你好"

    override func setUp() async throws {
        Self.raised = []
        SJSetRaiseHandler { name, call in
            let raise = Raise(name: name.rawValue, call: String(cString: call))
            MainActor.assumeIsolated { ShanjieObjCTests.raised.append(raise) }
        }
    }

    override func tearDown() async throws {
        SJSetRaiseHandler(nil)
    }

    private func client(raising name: NSExceptionName? = nil) -> SJFClient {
        let c = SJFClient()
        c.raises = name
        c.secret = secret
        return c
    }

    private func controller(_ client: SJFClient?, raising name: NSExceptionName? = nil) -> SJFController {
        let c = SJFController()
        c.answer = client
        c.raises = name
        return c
    }

    // MARK: Without an exception

    func testAnswersArePassedOn() {
        let c = client()
        c.bundle = "com.example.app"
        c.selected = NSRange(location: 3, length: 2)
        c.marked = NSRange(location: 7, length: 4)
        c.substring = NSAttributedString(string: "前文")
        c.rect = NSRect(x: 300, y: 400, width: 0, height: 18)
        c.level = 1000

        XCTAssertIdentical(SJControllerClient(controller(c)), c)
        XCTAssertNil(SJControllerClient(controller(nil)))
        XCTAssertEqual(SJBundleIdentifier(c), "com.example.app")
        XCTAssertEqual(SJSelectedRange(c), NSRange(location: 3, length: 2))
        var marked = NSRange()
        XCTAssertTrue(SJMarkedRange(c, &marked))
        XCTAssertEqual(marked, NSRange(location: 7, length: 4))
        c.marked = Self.notFound
        XCTAssertTrue(SJMarkedRange(c, &marked), "nothing marked is an answer, not a failure")
        XCTAssertEqual(marked, Self.notFound)
        XCTAssertTrue(SJMarkedRange(c, nil))
        XCTAssertEqual(SJAttributedSubstring(c, NSRange(location: 1, length: 2))?.string, "前文")
        XCTAssertEqual(c.range, NSRange(location: 1, length: 2))
        var level: CGWindowLevel = 0
        XCTAssertTrue(SJWindowLevel(c, &level))
        XCTAssertEqual(level, 1000)
        XCTAssertTrue(SJWindowLevel(c, nil))
        XCTAssertIdentical(SJPerformObject(c, Self.answer) as AnyObject, c.object)
        XCTAssertEqual(Self.raised, [])
    }

    func testTextIsPassedOn() {
        let c = client()
        XCTAssertTrue(SJInsertText(c, "你好", NSRange(location: 5, length: 1)))
        XCTAssertEqual(c.text as? String, "你好")
        XCTAssertEqual(c.replacement, NSRange(location: 5, length: 1))
        let marked = NSAttributedString(string: "ㄋㄧˇ", attributes: [.underlineStyle: 1])
        XCTAssertTrue(SJSetMarkedText(c, marked, NSRange(location: 2, length: 1), Self.notFound))
        XCTAssertEqual(c.text as? NSAttributedString, marked)
        XCTAssertEqual(c.selection, NSRange(location: 2, length: 1))
        XCTAssertEqual(c.replacement, Self.notFound)
        XCTAssertEqual(c.calls, ["insertText:replacementRange:", "setMarkedText:selectionRange:replacementRange:"])
        XCTAssertEqual(Self.raised, [])
    }

    func testLineRectangle() {
        let c = client()
        c.rect = NSRect(x: 300, y: 400, width: 0, height: 18)
        var raised = ObjCBool(true)
        XCTAssertEqual(SJLineHeightRect(c, 4, &raised), c.rect)
        XCTAssertEqual(c.index, 4)
        XCTAssertFalse(raised.boolValue, "a value left from an earlier call is cleared")
        XCTAssertEqual(SJLineHeightRect(c, 0, nil), c.rect)
        c.leavesRect = true
        XCTAssertEqual(SJLineHeightRect(c, 0, nil), Self.untouched)
        XCTAssertEqual(Self.raised, [])
    }

    // MARK: Raising

    /// All ten functions with each exception: the value given instead, one call to the client, and one report with the two names.
    func testEveryCallCatches() {
        for name in Self.names {
            let c = client(raising: name)
            c.rect = NSRect(x: 300, y: 400, width: 0, height: 18)  // written before the exception, not to be used
            let raising = controller(c, raising: name)
            var level: CGWindowLevel = 7
            var raised = ObjCBool(false)
            var marked = NSRange(location: 7, length: 4)
            let text = NSAttributedString(string: "字")
            let rows: [(String, () -> Bool)] = [
                ("SJControllerClient", { SJControllerClient(raising) == nil }),
                ("SJBundleIdentifier", { SJBundleIdentifier(c) == nil }),
                ("SJInsertText", { !SJInsertText(c, "字", Self.notFound) }),
                ("SJSetMarkedText", { !SJSetMarkedText(c, text, NSRange(location: 1, length: 0), Self.notFound) }),
                ("SJSelectedRange", { SJSelectedRange(c) == Self.notFound }),
                ("SJMarkedRange", { !SJMarkedRange(c, &marked) && marked == Self.notFound }),
                ("SJAttributedSubstring", { SJAttributedSubstring(c, NSRange(location: 0, length: 1)) == nil }),
                ("SJLineHeightRect", { SJLineHeightRect(c, 0, &raised) == Self.untouched && raised.boolValue }),
                ("SJWindowLevel", { !SJWindowLevel(c, &level) && level == 7 }),
                ("SJPerformObject", { SJPerformObject(c, Self.answer) == nil }),
            ]
            for (call, givesFallback) in rows {
                Self.raised = []
                let before = c.calls.count
                XCTAssertTrue(givesFallback(), "\(call), \(name.rawValue)")
                XCTAssertEqual(Self.raised, [Raise(name: name.rawValue, call: call)])
                XCTAssertEqual(c.calls.count - before, call == "SJControllerClient" ? 0 : 1, "\(call) reached the client")
            }
            // The optional results may be left out.
            XCTAssertFalse(SJMarkedRange(c, nil))
            XCTAssertFalse(SJWindowLevel(c, nil))
            XCTAssertEqual(SJLineHeightRect(c, 0, nil), Self.untouched)
        }
    }

    /// The client may have the text before it raises: a second attempt could insert it twice.
    func testInsertTextIsSentOnce() {
        let c = client(raising: .genericException)
        XCTAssertFalse(SJInsertText(c, "你好", Self.notFound))
        XCTAssertEqual(c.calls, ["insertText:replacementRange:"])
        XCTAssertEqual(c.text as? String, "你好", "the client had the text")
    }

    /// The reason and userInfo carry a marker, as a client's could carry the user's text: neither is passed on, nor even read.
    func testOnlyTheNamesAreReported() {
        let c = client(raising: .invalidArgumentException)
        let bySystem = SJFException.privateReadsOfAThrow()
        SJFException.privateReads = 0
        XCTAssertFalse(SJInsertText(c, secret, Self.notFound))
        XCTAssertNil(SJPerformObject(c, Self.answer))
        XCTAssertEqual(SJFException.privateReads, 2 * bySystem)
        XCTAssertEqual(Self.raised, [
            Raise(name: "NSInvalidArgumentException", call: "SJInsertText"),
            Raise(name: "NSInvalidArgumentException", call: "SJPerformObject"),
        ])
        XCTAssertFalse("\(Self.raised)".contains("secret"))
    }

    func testCatchesWithoutAHandler() {
        SJSetRaiseHandler(nil)
        XCTAssertNil(SJBundleIdentifier(client(raising: .rangeException)))
        XCTAssertEqual(Self.raised, [])
    }

    /// An unknown selector is an exception too.
    func testPerformObjectWithoutTheMethod() {
        XCTAssertNil(SJPerformObject(NSObject(), Self.answer))
        XCTAssertEqual(Self.raised, [Raise(name: "NSInvalidArgumentException", call: "SJPerformObject")])
    }

    /// What `ClientAdapter.lineRect` relies on: an index the client refuses with an exception does not end the search.
    func testAnIndexThatRaisesDoesNotStopTheLineSearch() {
        let screens = [NSRect(x: 0, y: 0, width: 1440, height: 900)]
        let c = client(raising: .rangeException)
        c.rect = NSRect(x: 300, y: 400, width: 0, height: 18)
        c.raisesFromIndex = 3
        var asked: [Int] = []
        let ask: (Int) -> NSRect = { asked.append($0); return SJLineHeightRect(c, UInt($0), nil) }
        XCTAssertEqual(LineRect.first(cursor: 4, length: 4, screens: screens, ask: ask), c.rect)
        XCTAssertEqual(asked, [3, 2])
        asked = []
        c.raisesFromIndex = 0
        XCTAssertNil(LineRect.first(cursor: 9, length: 9, screens: screens, ask: ask))
        XCTAssertEqual(asked, [8, 7, 6, 0])
    }

    // MARK: Memory

    /// -fobjc-arc-exceptions: without it the object stays alive. The fixture is built with the constant ShanjieObjC is built with.
    func testAnExceptionReleasesWhatTheBlockHolds() {
        weak var held: NSObject?
        autoreleasepool {
            SJFRaiseWhileHolding { object in held = object }
        }
        XCTAssertNil(held)
    }

    /// The objects passed to each function, answered and raising, are gone after it.
    func testNothingIsLeaked() {
        for name in [nil] + Self.names.map(Optional.some) {
            weak var weakClient: SJFClient?
            weak var weakController: SJFController?
            weak var weakObject: NSObject?
            weak var weakText: NSAttributedString?
            autoreleasepool {
                let c = client(raising: name)
                let text = NSAttributedString(string: "字", attributes: [.underlineStyle: 1])
                let owner = controller(c, raising: name)
                (weakClient, weakController, weakObject, weakText) = (c, owner, c.object, text)
                _ = SJControllerClient(owner)
                _ = SJBundleIdentifier(c)
                _ = SJInsertText(c, "字", Self.notFound)
                _ = SJSetMarkedText(c, text, Self.notFound, Self.notFound)
                _ = SJSelectedRange(c)
                _ = SJMarkedRange(c, nil)
                _ = SJAttributedSubstring(c, NSRange(location: 0, length: 1))
                _ = SJLineHeightRect(c, 0, nil)
                _ = SJWindowLevel(c, nil)
                for _ in 0..<3 { _ = SJPerformObject(c, Self.answer) }
                XCTAssertNotNil(weakObject)
            }
            let label = name?.rawValue ?? "no exception"
            XCTAssertNil(weakClient, label)
            XCTAssertNil(weakController, label)
            XCTAssertNil(weakObject, label)
            XCTAssertNil(weakText, label)
        }
    }
}
