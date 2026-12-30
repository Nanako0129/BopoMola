import Foundation

/// How a value read back from UserDefaults becomes a setting. Anything the app did not write itself (a hand-written `defaults write`, a
/// configuration profile, a damaged file) that is not exactly the expected kind reads as absent (`nil`), and the setting keeps its default.
/// Pure functions, so the tests reach them without a UserDefaults domain.
public enum StoredValue {
    /// A boolean, or the number 0 or 1. A string is absent, `"YES"` and `"NO"` included.
    public static func bool(_ value: Any?) -> Bool? { value as? Bool }

    /// A whole number (exact integer `NSNumber`). Rejects booleans (`CFBoolean`) and floating-point numbers (`Double`/`Float`).
    public static func int(_ value: Any?) -> Int? {
        guard let n = value as? NSNumber,
              CFGetTypeID(n) != CFBooleanGetTypeID(),
              !CFNumberIsFloatType(n)
        else { return nil }
        return Int(exactly: n)
    }

    /// A whole number in 0...`UInt32.max`.
    public static func uint32(_ value: Any?) -> UInt32? { (value as? Int).flatMap { UInt32(exactly: $0) } }

    /// A finite number (the settings snapshot's JSON cannot carry any other).
    public static func finite(_ value: Any?) -> Double? { (value as? Double).flatMap { $0.isFinite ? $0 : nil } }
}
