// swift-tools-version: 6.0
import Foundation
import PackageDescription

// The Rust core is linked as the static library `cargo build --release -p core` produces
// (docs/spec/macos-shell.md §1). Linking the archive by its full path, rather than `-lcore`
// with a search path, means no other libcore.dylib or .a anywhere on the search path can be
// picked up instead. scripts/build-app.sh builds it first; `swift test` needs it built too.
let repoRoot = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().path
let libcore = repoRoot + "/target/release/libcore.a"

// What a @try block holds is released when an exception leaves it (docs/spec/macos-shell.md §2.4); off by default in Objective-C. One
// constant for ShanjieObjC and its test fixtures, so that taking the flag out fails `ShanjieObjCTests`.
let arcExceptions: [CSetting] = [.unsafeFlags(["-fobjc-arc-exceptions"])]

let package = Package(
    name: "Shanjie",
    platforms: [.macOS("14.0")],
    // The first external dependency (docs/spec/install-and-update.md §2.2, §3.7, §7.2–§7.4): Sparkle, pinned exactly. 2.9.0 added signed
    // feeds, 2.9.2 fixed two security issues, 2.9.5 and 2.9.6 three more, and 2.11.1 added hardening keys (`SUAllowsPackageUpdates`,
    // `SUAllowsKeyRotationBeforeExtraction`, `SURequireFeedBundleIdentifier`; docs/spec/install-and-update.md §2.2–§2.4, where a
    // sandboxed input method drives Sparkle's installer outside the sandbox). The official prebuilt framework, whose binary is pinned by the checksum in
    // Sparkle's own Package.swift; Package.resolved is committed and every build resolves with --force-resolved-versions.
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.1"),
    ],
    targets: [
        // Header-only module over core/include/shanjie.h; see Sources/CShanjie/module.modulemap.
        .systemLibrary(name: "CShanjie", path: "Sources/CShanjie"),
        // What the settings program and the input method share without the core (SETTINGS-PROC-1 §1.1): the setting value types,
        // the fixed strings, the candidate bar's cells and glass, the wire protocol and the settings view model. AppKit only: no
        // libcore, no Sparkle, no SwiftUI (the input method links it and must stay free of SwiftUI, A2).
        .target(name: "ShanjieSettingsKit"),
        .target(
            name: "ShanjieKit",
            dependencies: ["CShanjie", "ShanjieSettingsKit"],
            // Accelerate: core/src/tinylm.rs declares its symbols, and Rust's #[link(kind = "framework")] does not travel in the staticlib.
            linkerSettings: [.unsafeFlags([libcore]), .linkedFramework("Accelerate")]
        ),
        // TIS registration shared by `shanjie install` and the installer (docs/spec/install-and-update.md §5). ShanjieKit stays free of TIS.
        .target(
            name: "ShanjieInstall",
            dependencies: ["UpdateHost"],
            linkerSettings: [.linkedFramework("Carbon")]
        ),
        // The messages to the IMK controller and its text client, each in its own @try (docs/spec/macos-shell.md §2.4). Only the input
        // method links it: it brings InputMethodKit.
        .target(
            name: "ShanjieObjC",
            cSettings: arcExceptions,
            linkerSettings: [.linkedFramework("InputMethodKit"), .linkedFramework("AppKit")]
        ),
        .executableTarget(
            name: "Shanjie",
            // Sparkle only here: ShanjieKit and the tests stay free of it (the update decisions they test live in ShanjieKit).
            dependencies: ["ShanjieKit", "ShanjieObjC", "ShanjieInstall", "UpdateHost", .product(name: "Sparkle", package: "Sparkle")],
            // The IMK glue only: IMKInputController's overrides cannot be main-actor isolated in
            // the Swift 6 mode, so the main-thread requirement is checked at run time instead
            // (MainActor.assumeIsolated). ShanjieKit and the tests stay in the Swift 6 mode.
            swiftSettings: [.swiftLanguageMode(.v5)],
            // Sparkle.framework sits in Contents/Frameworks/Updater of the bundle (scripts/build-app.sh, docs/spec/install-and-update.md
            // §2.4). Contents/Frameworks itself is no longer searched, so a framework left there fails at launch;
            // SwiftPM adds @loader_path (Contents/MacOS) on its own, where the build puts nothing but the executable.
            linkerSettings: [.linkedFramework("Carbon"), .linkedFramework("InputMethodKit"),
                             .unsafeFlags(["-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks/Updater"])]
        ),
        // 善解設定.app (SETTINGS-PROC-1), embedded at Contents/Helpers of the input method: the settings window, SwiftUI, in its own
        // process. No libcore, no Sparkle (scripts/check-app.sh checks both).
        .executableTarget(
            name: "ShanjieSettings",
            dependencies: ["ShanjieSettingsKit"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        // 安裝善解輸入法.app; AppKit only, the window is built in code.
        .executableTarget(
            name: "ShanjieInstaller",
            dependencies: ["ShanjieInstall"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .executableTarget(
            name: "ShanjieEnable",
            dependencies: ["ShanjieInstall"]
        ),
        // The decisions of the standalone updater (docs/spec/install-and-update.md §4.1–§4.5) and its signature checks (§3.6, §4.3);
        // Foundation and Security only.
        .target(name: "UpdateHost"),
        // 善解更新.app, embedded at Contents/Helpers of the input method (scripts/build-app.sh). Sparkle.framework sits in its own
        // Contents/Frameworks, which SwiftPM's @loader_path (Contents/MacOS) does not reach, hence the rpath.
        .executableTarget(
            name: "ShanjieUpdater",
            dependencies: ["UpdateHost", .product(name: "Sparkle", package: "Sparkle")],
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [.unsafeFlags(["-Xlinker", "-rpath", "-Xlinker", "@executable_path/../Frameworks"])]
        ),
        .testTarget(name: "UpdateHostTests", dependencies: ["UpdateHost"]),
        .testTarget(name: "ShanjieKitTests", dependencies: ["ShanjieKit", "ShanjieSettingsKit"]),
        .testTarget(name: "ShanjieInstallTests", dependencies: ["ShanjieInstall"]),
        // Clients that raise, for ShanjieObjCTests only: Swift can neither raise nor catch an Objective-C exception.
        .target(name: "ShanjieObjCFixtures", path: "Tests/ShanjieObjCFixtures", cSettings: arcExceptions),
        .testTarget(name: "ShanjieObjCTests", dependencies: ["ShanjieObjC", "ShanjieObjCFixtures", "ShanjieKit"]),
    ]
)
