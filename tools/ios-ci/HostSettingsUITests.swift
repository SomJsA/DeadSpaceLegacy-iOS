/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
import XCTest

final class HostSettingsUITests: XCTestCase {
    private let hostBundleIdentifier = "dev.somjs.deadspacelegacy.nojithost"

    func testFrameRateRoundTrip() {
        continueAfterFailure = false
        let host = XCUIApplication(bundleIdentifier: hostBundleIdentifier)
        let settings = XCUIApplication(bundleIdentifier: "com.apple.Preferences")

        activateRunningHost(host)
        setFrameRate("30 FPS", host: host, settings: settings)
        setFrameRate("Use Game Options", host: host, settings: settings)
    }

    private func setFrameRate(_ value: String, host: XCUIApplication, settings: XCUIApplication) {
        tap(host.buttons["host-settings-button"])
        XCTAssertTrue(settings.wait(for: .runningForeground, timeout: 15), "Settings did not open")

        let identifier = NSPredicate(format: "identifier == %@", hostBundleIdentifier)
        let appRow = settings.buttons.matching(identifier).firstMatch
        if appRow.waitForExistence(timeout: 12) {
            tap(appRow)
        }
        if !settings.navigationBars["Frame Rate Limit"].exists {
            tap(settingsRow("Frame Rate Limit", in: settings))
        }
        tap(settingsRow(value, in: settings))
        attachScreen("Settings - \(value)")

        XCTAssertTrue([.runningBackground, .runningBackgroundSuspended].contains(host.state))
        activateRunningHost(host)
        attachScreen("Host after return - \(value)")
    }

    private func settingsRow(_ title: String, in settings: XCUIApplication) -> XCUIElement {
        let row = NSPredicate(format: "label == %@ OR label BEGINSWITH %@", title, title + ",")
        let button = settings.buttons.matching(row).firstMatch
        if button.waitForExistence(timeout: 2) {
            return button
        }
        let label = settings.staticTexts[title].firstMatch
        if label.waitForExistence(timeout: 2) {
            return label
        }
        return settings.cells.matching(row).firstMatch
    }

    private func activateRunningHost(_ host: XCUIApplication) {
        XCTAssertTrue(
            [.runningForeground, .runningBackground, .runningBackgroundSuspended].contains(host.state),
            "The preinstalled host is no longer running"
        )
        host.activate()
        XCTAssertTrue(host.wait(for: .runningForeground, timeout: 15))
        XCTAssertTrue(host.buttons["host-settings-button"].waitForExistence(timeout: 10))
    }

    private func tap(_ element: XCUIElement) {
        XCTAssertTrue(element.waitForExistence(timeout: 10), "Missing control: \(element)")
        XCTAssertTrue(element.isHittable, "Inaccessible control: \(element)")
        element.tap()
    }

    private func attachScreen(_ name: String) {
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
