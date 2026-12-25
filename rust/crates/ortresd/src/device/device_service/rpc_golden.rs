//! What Node says of `packages/contracts/src/device.ts`, a JSON object to a line.

/// `taken`: whether the method's schema decodes `payload`, and to itself.
pub const INPUTS: &str = r#"{"method":"device.configure","payload":{},"taken":true}
{"method":"device.configure","payload":{"enabled":true},"taken":true}
{"method":"device.configure","payload":{"enabled":"true"},"taken":false}
{"method":"device.configure","payload":{"agentAccessEnabled":false,"onboardingCompleted":true},"taken":true}
{"method":"device.configure","payload":{"onboardingCompleted":null},"taken":false}
{"method":"device.configure","payload":[],"taken":false}
{"method":"device.configure","payload":null,"taken":false}
{"method":"device.list","payload":{},"taken":true}
{"method":"device.list","payload":{"updateTool":"hub"},"taken":true}
{"method":"device.list","payload":{"updateTool":"agent","inspectOnly":true},"taken":true}
{"method":"device.list","payload":{"updateTool":""},"taken":false}
{"method":"device.list","payload":{"inspectOnly":1},"taken":false}
{"method":"device.list","payload":{"retryHostId":"mac"},"taken":true}
{"method":"device.list","payload":{"retryHostId":""},"taken":false}
{"method":"device.list","payload":{"retryHostId":"mac "},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios"},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":"mac"},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":" mac"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":""},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":null},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","platform":"ios"},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1 ","platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":1,"platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"\ufeffd1","platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"\u0085d1","platform":"ios"},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"ios","other":1},"taken":true}
{"method":"device.open","payload":{"deviceId":"d1","platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":" t1","deviceId":"d1","platform":"ios"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"web"},"taken":false}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"android","boot":false},"taken":true}
{"method":"device.open","payload":{"threadId":"t1","deviceId":"d1","platform":"android","boot":0},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":"mac"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":" mac"},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":""},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":null},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1 "},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":1},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"\ufeffd1"},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"\u0085d1"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","deviceId":"d1","other":1},"taken":true}
{"method":"device.close","payload":{"threadId":"t1"},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","shutdown":true},"taken":true}
{"method":"device.close","payload":{"threadId":"t1","shutdown":null},"taken":false}
{"method":"device.close","payload":{"threadId":""},"taken":false}
{"method":"device.close","payload":{"threadId":"t1","deviceId":null},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios"},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":"mac"},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":" mac"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":""},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":null},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","platform":"ios"},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","platform":"ios"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"d1 ","platform":"ios"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":1,"platform":"ios"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"\ufeffd1","platform":"ios"},"taken":false}
{"method":"device.shutdown","payload":{"deviceId":"\u0085d1","platform":"ios"},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"d1","platform":"ios","other":1},"taken":true}
{"method":"device.shutdown","payload":{"deviceId":"d1"},"taken":false}
{"method":"device.detail","payload":{"deviceId":"d1"},"taken":true}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":"mac"},"taken":true}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":" mac"},"taken":false}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":""},"taken":false}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":null},"taken":false}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.detail","payload":{"deviceId":"d1","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.detail","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.detail","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.detail","payload":{"deviceId":"d1 "},"taken":false}
{"method":"device.detail","payload":{"deviceId":1},"taken":false}
{"method":"device.detail","payload":{"deviceId":"\ufeffd1"},"taken":false}
{"method":"device.detail","payload":{"deviceId":"\u0085d1"},"taken":true}
{"method":"device.detail","payload":{"deviceId":"d1","other":1},"taken":true}
{"method":"device.detail","payload":{},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":"mac"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":" mac"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":""},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":null},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","hostId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"},"taken":false}
{"method":"device.action","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","type":"shake"},"taken":true}
{"method":"device.action","payload":{"deviceId":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx","type":"shake"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1 ","type":"shake"},"taken":false}
{"method":"device.action","payload":{"deviceId":1,"type":"shake"},"taken":false}
{"method":"device.action","payload":{"deviceId":"\ufeffd1","type":"shake"},"taken":false}
{"method":"device.action","payload":{"deviceId":"\u0085d1","type":"shake"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"shake","other":1},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"clearLocation"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"unknown"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setAppearance","value":"dark"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setAppearance","value":"blue"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setTextSize","value":"extra-large"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setTextSize","value":"huge"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"reduceMotion","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"increaseContrast","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"reduceTransparency","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"showBorders","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"voiceOver","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"networkEnabled","value":true},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"wifi","value":true},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setToggle","setting":"voiceOver","value":"on"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLiquidGlass","value":"tinted"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLiquidGlass","value":"none"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"none"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"grayscale"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"red-green"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"green-red"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"blue-yellow"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setColorFilter","value":"sepia"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setOrientation","value":"portrait"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setOrientation","value":"landscape_left"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setOrientation","value":"portrait_upside_down"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setOrientation","value":"landscape_right"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setOrientation","value":"flat"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLocation","latitude":90,"longitude":-180},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLocation","latitude":90.1,"longitude":0},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLocation","latitude":0,"longitude":181},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLocation","latitude":"1","longitude":0},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setLocation","latitude":1},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"camera","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"microphone","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"photos","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"contacts","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"calendar","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"reminders","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"location","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"notifications","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"motion","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"media-library","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"faceid","decision":"grant"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"wifi","decision":"grant"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"a","permission":"camera","decision":"allow"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"setPermission","appId":"","permission":"camera","decision":"reset"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"openUrl","url":"app://x"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"openUrl","url":" app://x"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"openUrl","url":""},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"launchApp","appId":"a"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"terminateApp","appId":"a"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"terminateApp"},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"sendPush","appId":"a","payload":"{}"},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"sendPush","appId":"a","payload":{"aps":{}}},"taken":true}
{"method":"device.action","payload":{"deviceId":"d1","type":"sendPush","appId":"a","payload":[]},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"sendPush","appId":"a","payload":null},"taken":false}
{"method":"device.action","payload":{"deviceId":"d1","type":"sendPush","payload":"{}"},"taken":false}"#;

/// The service's `state` and its encoding with `DeviceServiceState`.
pub const STATES: &str = r#"{"state":{"supportsHostRetry":true,"supportsToolUpdate":true,"supportsToolInspection":true,"supportsEasHosts":true,"supportsSimlockHosts":true,"hosts":[{"id":"local","label":"local","kind":"local","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false},{"id":"mac","label":"mac","kind":"ssh","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false},{"id":"expo","label":"expo","kind":"eas","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false},{"id":"pool","label":"pool","kind":"simlock","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false}],"hostStatus":"ready","hostStatuses":{"local":{"status":"ready"},"mac":{"status":"failed","detail":"Offline"}},"devices":[{"hostId":"local","id":"d1","platform":"ios","name":"iPhone","version":"26.0","booted":true,"physical":false}],"sessions":[{"threadId":"t1","hostId":"local","deviceId":"d1","platform":"ios","openedAt":"2026-01-01T00:00:00.000Z"}],"onboardingCompleted":true,"agentAccessEnabled":false,"hubBasePath":"/api/device-hub","revision":3},"wire":{"supportsHostRetry":true,"supportsToolUpdate":true,"supportsToolInspection":true,"supportsEasHosts":true,"supportsSimlockHosts":true,"hostStatus":"ready","hostStatuses":{"local":{"status":"ready"},"mac":{"status":"failed","detail":"Offline"}},"devices":[{"hostId":"local","id":"d1","platform":"ios","name":"iPhone","version":"26.0","booted":true,"physical":false}],"sessions":[{"threadId":"t1","hostId":"local","deviceId":"d1","platform":"ios","openedAt":"2026-01-01T00:00:00.000Z"}],"onboardingCompleted":true,"agentAccessEnabled":false,"hubBasePath":"/api/device-hub","revision":3,"hosts":[{"id":"local","label":"local","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false,"kind":"local"},{"id":"mac","label":"mac","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false,"kind":"ssh"}],"easHosts":[{"id":"expo","label":"expo","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false,"kind":"eas"}],"simlockHosts":[{"id":"pool","label":"pool","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false,"kind":"simlock"}]}}
{"state":{"supportsHostRetry":true,"supportsToolUpdate":true,"supportsToolInspection":true,"supportsEasHosts":true,"supportsSimlockHosts":true,"hosts":[{"id":"local","label":"local","kind":"local","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false}],"hostStatus":"ready","hostStatuses":{"local":{"status":"ready"},"mac":{"status":"failed","detail":"Offline"}},"devices":[{"hostId":"local","id":"d1","platform":"ios","name":"iPhone","version":"26.0","booted":true,"physical":false}],"sessions":[{"threadId":"t1","hostId":"local","deviceId":"d1","platform":"ios","openedAt":"2026-01-01T00:00:00.000Z"}],"onboardingCompleted":true,"agentAccessEnabled":false,"hubBasePath":"/api/device-hub","revision":3},"wire":{"supportsHostRetry":true,"supportsToolUpdate":true,"supportsToolInspection":true,"supportsEasHosts":true,"supportsSimlockHosts":true,"hostStatus":"ready","hostStatuses":{"local":{"status":"ready"},"mac":{"status":"failed","detail":"Offline"}},"devices":[{"hostId":"local","id":"d1","platform":"ios","name":"iPhone","version":"26.0","booted":true,"physical":false}],"sessions":[{"threadId":"t1","hostId":"local","deviceId":"d1","platform":"ios","openedAt":"2026-01-01T00:00:00.000Z"}],"onboardingCompleted":true,"agentAccessEnabled":false,"hubBasePath":"/api/device-hub","revision":3,"hosts":[{"id":"local","label":"local","platforms":[{"platform":"ios","available":false,"reason":"Off"}],"hubInstalled":true,"agentDeviceInstalled":false,"kind":"local"}],"easHosts":[],"simlockHosts":[]}}"#;
