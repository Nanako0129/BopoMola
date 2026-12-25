import XCTest
@testable import ShanjieKit

/// The conversions between a raw stored preference and a setting: a value of another kind reads as absent, never as a wrong setting.
final class StoredValueTests: XCTestCase {
    func testBoolTakesBooleansAndZeroOrOneOnly() {
        for (value, expected) in [(true, true), (false, false), (NSNumber(value: 0), false), (NSNumber(value: 1), true)] as [(Any, Bool)] {
            XCTAssertEqual(StoredValue.bool(value), expected, "\(value)")
        }
        XCTAssertNil(StoredValue.bool(nil))
        for value in [NSNumber(value: 2), NSNumber(value: -1), NSNumber(value: 0.5), "NO", "YES", "", Data(), [1], ["a": 1], Date()] as [Any] {
            XCTAssertNil(StoredValue.bool(value), "\(value)")
        }
    }

    func testUInt32TakesWholeNumbersInRangeOnly() {
        for (value, expected) in [(NSNumber(value: 0), 0), (NSNumber(value: 63), 63), (NSNumber(value: 4_294_967_295), .max),
                                  (NSNumber(value: 3.0), 3)] as [(NSNumber, UInt32)] {
            XCTAssertEqual(StoredValue.uint32(value), expected, "\(value)")
        }
        XCTAssertNil(StoredValue.uint32(nil))
        for value in [NSNumber(value: -1), NSNumber(value: 4_294_967_296), NSNumber(value: Int.min), NSNumber(value: UInt64.max), NSNumber(value: 3.5),
                      NSNumber(value: Double.nan), NSNumber(value: Double.infinity), "3", Data()] as [Any] {
            XCTAssertNil(StoredValue.uint32(value), "\(value)")
        }
    }

    func testFiniteRefusesNaNInfinityAndStrings() {
        for value in [-5, 0, 0.25, 1e300] { XCTAssertEqual(StoredValue.finite(NSNumber(value: value)), value) }
        XCTAssertNil(StoredValue.finite(nil))
        for value in [NSNumber(value: Double.nan), NSNumber(value: Double.infinity), NSNumber(value: -Double.infinity), "0.5", Data()] as [Any] {
            XCTAssertNil(StoredValue.finite(value), "\(value)")
        }
    }
}
