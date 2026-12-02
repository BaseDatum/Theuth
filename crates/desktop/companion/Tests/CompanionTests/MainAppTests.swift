import Testing
@testable import Companion

struct MainAppTests {
    @Test func isTheuthAppMatchesMainAppAndDevBuildsOnly() {
        #expect(MainApp.isTheuthApp(bundleId: "io.theuth.mac"))
        #expect(MainApp.isTheuthApp(bundleId: "io.theuth.mac.glass198dev"))
        #expect(!MainApp.isTheuthApp(bundleId: "io.theuth.mac.companion"))
        #expect(!MainApp.isTheuthApp(bundleId: "io.theuth.macx"))
        #expect(!MainApp.isTheuthApp(bundleId: "com.apple.Notes"))
        #expect(!MainApp.isTheuthApp(bundleId: nil))
        #expect(!MainApp.isTheuthApp(bundleId: ""))
    }
}
