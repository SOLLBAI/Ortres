//! Text of the device tab, as in `DevicePanel.tsx`, `DeviceSetup.tsx` and `DeviceStreamView.tsx`.

pub const DEVICES: &str = "Devices";
pub const DEVICE_HOST: &str = "Device host";
pub const IOS_SIMULATORS: &str = "iOS Simulators";
pub const ANDROID_EMULATORS: &str = "Android Emulators";
pub const RUNNING: &str = "Running";
pub const STOPPED: &str = "Stopped";
pub const OPEN: &str = "Open";
pub const START: &str = "Start";
pub const STARTING: &str = "Starting {names}… This can take a minute.";
pub const OPENING_DEVICE: &str = "Opening device…";
pub const STARTING_DEVICE: &str = "Starting device…";
pub const INSTALLING_SUPPORT: &str = "Installing device support…";
pub const FINDING: &str = "Finding devices…";
pub const RETRY: &str = "Retry";
pub const RETRYING: &str = "Retrying…";
pub const HUB_FAILED: &str = "The device hub failed to start.";
pub const NONE_FOUND: &str = "No simulators or emulators were found on this environment.";
pub const NO_ANDROID: &str = "No Android virtual devices found. Create one in Android Studio's Device Manager, then refresh.";
pub const REFRESH: &str = "Refresh devices";
pub const DISMISS_ERROR: &str = "Dismiss device error";
pub const RETRY_DISCOVERY: &str = "Retry device discovery on {host}";

pub const SET_UP: &str = "Set up devices";
pub const SET_UP_TEXT: &str =
    "Review what runs on this environment before using simulators and emulators.";
pub const STEPS: [&str; 3] = ["Device hub", "Simulators", "Agent access"];
pub const ENABLE_HUB: &str = "Enable the device hub";
pub const HUB_TEXT: &str = "Enable this environment to open simulators and emulators, whether they run here or on a remote device host.";
pub const ENABLE_HUB_LABEL: &str = "Enable device hub";
pub const INSTALLING_HUB: &str = "Installing device hub…";
pub const STARTING_HUB: &str = "Starting device hub…";
pub const UPDATING_HUB: &str = "Updating device hub…";
pub const HUB_READY: &str = "Device hub is ready.";
pub const CHECK_SUPPORT: &str = "Check simulator support";
pub const EITHER_PLATFORM: &str =
    "You can use either platform. Fixing a missing platform does not block the other one.";
pub const CHECKING: &str = "Checking…";
pub const CHECK_AGAIN: &str = "Check again";
pub const ALLOW_CONTROL: &str = "Allow agent control";
pub const AGENT_TEXT: &str = "Allow new agent sessions in this environment to start and control local and remote devices, with required tools set up automatically.";
pub const ALLOW_LABEL: &str = "Allow agents to control devices";
pub const AGENT_READY: &str = "Agent tools are ready.";
pub const LEAVE_OFF: &str =
    "Leave this off to keep manual device controls without giving agents access.";
pub const BACK: &str = "Back";
pub const CONTINUE: &str = "Continue";
pub const SAVING: &str = "Saving…";
pub const DONE: &str = "Done";
pub const ANDROID_INCOMPLETE: &str =
    "The Android device list may be incomplete. Check the device host and try again.";
pub const NOT_DETECTED: &str = "{platform} support was not detected.";
pub const NOT_LISTED: &str =
    "No {platform} devices were listed because device discovery reported a problem.";
pub const NO_IOS_RUNTIME: &str = "Xcode is installed, but no iOS Simulator is available. Install a runtime in Xcode Settings → Components.";
pub const NO_ANDROID_DEVICE: &str = "The Android SDK is installed, but no virtual device exists. Create one in Android Studio → Device Manager.";
pub const EAS_IOS: &str = "{host} starts iOS Simulators in the cloud with Expo Simulators.";
pub const EAS_ANDROID: &str = "{host} starts Android emulators in the cloud with Expo Simulators.";
pub const IOS_ON: &str = "Xcode and iOS Simulator are available on {host}.";
pub const IOS_HERE: &str = "Xcode and iOS Simulator are available.";
pub const ANDROID_ON: &str = "The Android SDK and Emulator are available on {host}.";
pub const ANDROID_HERE: &str = "The Android SDK and Emulator are available.";

pub const IOS_SCREEN: &str = "iOS Simulator screen";
pub const ANDROID_SCREEN: &str = "Android Emulator screen";
pub const CONNECTING_VIDEO: &str = "Connecting video…";
pub const NO_VIDEO: &str = "No video received from the device. Reconnect to try again.";
pub const CANNOT_RECEIVE: &str = "Could not receive the device stream. Reconnect to try again.";
pub const LEASE_ENDED: &str = "Device lease ended: {reason}";
pub const ENDED: &str = "ended";
pub const NO_WEBRTC: &str = "This browser cannot receive the device's WebRTC stream.";
pub const NO_DECODER: &str =
    "This browser cannot decode this device's stream (WebCodecs unavailable).";
pub const RECONNECT: &str = "Reconnect";
pub const INPUT_LOST: &str = "Input disconnected, reconnecting…";
pub const INPUT_LOST_DETAIL: &str = "Input disconnected ({detail}), reconnecting…";

pub const CONTROLS: &str = "Device controls";
pub const HOME: &str = "Home";
pub const ROTATE: &str = "Rotate device";
pub const BUTTON_BACK: &str = "Back";
pub const RECENTS: &str = "Recents";
pub const TURNS: [(&str, &str); 2] = [("portrait", "Portrait"), ("landscape_left", "Landscape")];
pub const MORE: &str = "More device actions";
pub const POWER_OFF: &str = "Power off device";
pub const RETURN_TO_POOL: &str = "Return device to the pool";

pub const CANCEL: &str = "Cancel";
pub const TO_LIGHT: &str = "Switch device to light mode";
pub const TO_DARK: &str = "Switch device to dark mode";
pub const TEXT_SIZE: &str = "Device text size";
pub const TEXT_SIZES: [(&str, &str); 4] = [
    ("small", "Small"),
    ("default", "Default"),
    ("large", "Large"),
    ("extra-large", "Extra large"),
];
pub const CAPTURING: &str = "Capturing screenshot";
pub const SCREENSHOT: &str = "Save screenshot";
pub const SCREENSHOT_STATUS: &str = "Screenshot capture failed ({status}). Try again.";
pub const SCREENSHOT_CUT: &str = "The device returned an incomplete screenshot. Try again.";
pub const SCREENSHOT_FAILED: &str = "Screenshot capture failed. Try again.";

pub const NOT_CONNECTED: &str = "This environment is not connected.";

pub const TOOLS: &str = "Tools";
pub const DEVICE_TOOLS: &str = "Device tools";
pub const CLOSE_TOOLS: &str = "Close tools";
pub const READING: &str = "Reading device settings…";
pub const APP: &str = "App";
pub const FOREGROUND: &str = "Foreground";
pub const TERMINATE: &str = "Terminate";
pub const RELAUNCH: &str = "Relaunch";
pub const URL_HINT: &str = "https://… or myapp://";
pub const BUNDLE_HINT: &str = "Bundle ID or package name to launch";
pub const LAUNCH: &str = "Launch";
pub const SIMULATOR: &str = "Simulator";
pub const EMULATOR: &str = "Emulator";
pub const APPEARANCE: &str = "Appearance";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const TEXT_SIZE_ROW: &str = "Text size";
pub const LIQUID_GLASS: &str = "Liquid Glass";
pub const GLASS_CLEAR: &str = "Clear";
pub const TINTED: &str = "Tinted";
pub const COLOR_FILTER: &str = "Color filter";
pub const COLOR_FILTERS: [(&str, &str); 5] = [
    ("none", "None"),
    ("grayscale", "Grayscale"),
    ("red-green", "Red / green (protanopia)"),
    ("green-red", "Green / red (deuteranopia)"),
    ("blue-yellow", "Blue / yellow (tritanopia)"),
];
pub const ORIENTATION_ROW: &str = "Orientation";
pub const ROTATE_TO: &str = "Rotate to…";
pub const ORIENTATIONS: [(&str, &str); 4] = [
    ("portrait", "Portrait"),
    ("landscape_left", "Landscape left"),
    ("portrait_upside_down", "Upside down"),
    ("landscape_right", "Landscape right"),
];
pub const IOS_SWITCHES: [(&str, &str); 5] = [
    ("reduceMotion", "Reduce Motion"),
    ("increaseContrast", "Increase Contrast"),
    ("reduceTransparency", "Reduce Transparency"),
    ("showBorders", "Show Borders"),
    ("voiceOver", "VoiceOver"),
];
pub const ANDROID_SWITCHES: [(&str, &str); 2] = [
    ("reduceMotion", "Reduce Motion"),
    ("networkEnabled", "Network"),
];
pub const UNKNOWN: &str = "Unknown";
pub const LOCATION: &str = "Location";
pub const LATITUDE: &str = "Latitude";
pub const LONGITUDE: &str = "Longitude";
pub const LOCATION_PRESET: &str = "Location preset";
pub const PRESET: &str = "Preset…";
pub const PLACES: [(&str, f64, f64); 5] = [
    ("San Francisco", 37.7749, -122.4194),
    ("New York", 40.7128, -74.006),
    ("London", 51.5074, -0.1278),
    ("Stockholm", 59.3293, 18.0686),
    ("Tokyo", 35.6762, 139.6503),
];
pub const SET: &str = "Set";
pub const CLEAR: &str = "Clear";
pub const PERMISSIONS: &str = "Permissions";
pub const PERMISSION: &str = "Permission";
pub const APP_ID: &str = "App ID";
pub const IOS_PERMISSIONS: &[(&str, &str)] = &[
    ("camera", "Camera"),
    ("microphone", "Microphone"),
    ("photos", "Photos"),
    ("contacts", "Contacts"),
    ("calendar", "Calendar"),
    ("reminders", "Reminders"),
    ("location", "Location"),
    ("notifications", "Notifications"),
    ("motion", "Motion"),
    ("media-library", "Media library"),
    ("faceid", "Face ID"),
];
pub const ANDROID_PERMISSIONS: &[(&str, &str)] = &[
    ("camera", "Camera"),
    ("microphone", "Microphone"),
    ("photos", "Photos"),
    ("contacts", "Contacts"),
    ("calendar", "Calendar"),
    ("location", "Location"),
    ("notifications", "Notifications"),
    ("motion", "Physical activity"),
];
pub const GRANT: &str = "Grant";
pub const REVOKE: &str = "Revoke";
pub const RESET: &str = "Reset";
pub const PUSH: &str = "Push notification";
pub const ALERT_HINT: &str = "Alert text";
pub const SEND: &str = "Send";
pub const OPEN_APP_FIRST: &str = "Open an app first.";
pub const INSTALLING_TOOLS: &str = "Installing device tools…";
pub const STARTING_TOOLS: &str = "Starting device tools…";
pub const HOST_FAILED: &str = "Device support could not start.";
pub const HOST_FAILED_HELP: &str =
    "Check the host connection and network access, then retry. Your device settings are saved.";
pub const HOST_DIAGNOSTICS: &str = "Host diagnostics";
pub const ACCESSIBILITY: &str = "Accessibility";
pub const OVERLAY: &str = "Overlay element frames";
pub const EVENT_LOG: &str = "Event log";
pub const NO_EVENTS: &str = "No events yet.";
pub const FOLD: &str = "Fold device";
pub const UNFOLD: &str = "Unfold device";
pub const FOLD_FAILED: &str = "Could not change fold posture.";
pub const FOLD_STATUS: &str = "Fold command failed ({status}).";
