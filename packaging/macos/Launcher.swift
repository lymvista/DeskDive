import AppKit

// Finder supplies closed stdin. Own a private pipe for precisely the lifetime
// of one normal "run --text-only" session. EOF takes the CLI's shutdown path.
final class Launcher: NSObject, NSApplicationDelegate {
    private let child = Process()
    private let input = Pipe()
    private var quitting = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        // A resident daemon already owns the desktop. An attached text client
        // would wait on our private stdin forever with no UI of its own.
        let binary = Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/deskdive")
        let probe = Process()
        probe.executableURL = binary
        probe.arguments = ["daemon", "status", "--json"]
        probe.standardInput = FileHandle.nullDevice
        probe.standardOutput = FileHandle.nullDevice
        probe.standardError = FileHandle.nullDevice
        probe.terminationHandler = { process in
            DispatchQueue.main.async {
                if process.terminationStatus == 0 {
                    NSApp.terminate(nil)
                } else {
                    self.startSession(binary)
                }
            }
        }
        do {
            try probe.run()
        } catch {
            showError()
            NSApp.terminate(nil)
        }
    }

    private func startSession(_ binary: URL) {
        // The native DeskDive tray owns the menu and Quit action.
        child.executableURL = binary
        child.arguments = ["run", "--text-only"]
        child.standardInput = input
        child.standardOutput = FileHandle.nullDevice
        child.standardError = FileHandle.nullDevice
        child.terminationHandler = { process in
            DispatchQueue.main.async {
                if self.quitting {
                    NSApp.reply(toApplicationShouldTerminate: true)
                } else {
                    if process.terminationStatus != 0 { self.showError() }
                    NSApp.terminate(nil)
                }
            }
        }
        do {
            try child.run()
        } catch {
            showError()
            NSApp.terminate(nil)
        }
    }

    private func showError() {
        let alert = NSAlert()
        alert.messageText = "DeskDive could not run the desktop session."
        alert.informativeText = "Check desktop permissions and model configuration with deskdive doctor."
        alert.runModal()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard child.isRunning else { return .terminateNow }
        if !quitting {
            quitting = true
            input.fileHandleForWriting.closeFile()
        }
        return .terminateLater
    }
}

let launcher = Launcher()
let app = NSApplication.shared
app.delegate = launcher
app.run()
