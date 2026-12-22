import Cocoa
import InputMethodKit

let bundle = Bundle.main
let connectionName =
    bundle.infoDictionary?["InputMethodConnectionName"] as? String ?? "WubiInput_Connection"
let identifier = bundle.bundleIdentifier ?? "com.mulong.WubiInput"

// Warm the YAML code table and create the headless option engine before the
// first client connects, so the first keystroke has nothing to load.
ConfigEngine.setup()

// The server and status item must stay alive for the lifetime of the process.
let server = IMKServer(name: connectionName, bundleIdentifier: identifier)
if server == nil {
    NSLog("WubiInput: failed to create IMKServer (connection %@)", connectionName)
}
let statusBar = StatusBarController()

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.run()
