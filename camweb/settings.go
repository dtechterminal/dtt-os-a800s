package main

// Setting is one user-facing camera setting.
//
// Values and property names come from the official app's DR2800 ("Mai2800
// Mstar") configuration and the camera firmware: the app sends
// action=set&property=<Prop>&value=<v> to Config.cgi, which stores
// Camera.Menu.<Store>=<v> in nvconf and writes "MenuSet <Prop>=<v>" to the
// cardv FIFO. camweb does the same two steps directly.
type Setting struct {
	Group   string   `json:"group"`
	Prop    string   `json:"prop"`  // property name sent to cardv (MenuSet)
	Store   string   `json:"store"` // nvconf key suffix after "Camera.Menu."
	Label   string   `json:"label"`
	Help    string   `json:"help,omitempty"`
	Options []Option `json:"options"`
}

type Option struct {
	Value string `json:"value"`
	Label string `json:"label"`
}

func opts(pairs ...string) []Option {
	o := make([]Option, 0, len(pairs)/2)
	for i := 0; i+1 < len(pairs); i += 2 {
		o = append(o, Option{Value: pairs[i], Label: pairs[i+1]})
	}
	return o
}

var onOff = opts("ON", "On", "OFF", "Off")

func timeZones() []Option {
	zones := []string{"GMT-12:00", "GMT-11:00", "GMT-10:00", "GMT-9:00", "GMT-8:00", "GMT-7:00", "GMT-6:00",
		"GMT-5:00", "GMT-4:00", "GMT-3:00", "GMT-2:00", "GMT-1:00", "GMT+00", "GMT+1:00", "GMT+2:00", "GMT+3:00",
		"GMT+3:30", "GMT+4:00", "GMT+5:00", "GMT+5:30", "GMT+6:00", "GMT+7:00", "GMT+8:00", "GMT+9:00",
		"GMT+10:00", "GMT+11:00", "GMT+12:00", "GMT+13:00", "GMT+14:00"}
	o := make([]Option, len(zones))
	for i, z := range zones {
		o[i] = Option{Value: z, Label: z}
	}
	return o
}

var settingsSchema = []Setting{
	// Recording
	{Group: "Recording", Prop: "VideoRes", Store: "VideoRes", Label: "Video resolution",
		Options: opts("3840x2160P30", "4K 2160p", "2848x1600P30", "1600p", "1920x1080P30", "1080p")},
	{Group: "Recording", Prop: "EnCodingFormat", Store: "EnCodingFormat", Label: "Video codec",
		Help:    "H.265 gives smaller files; H.264 plays on more devices.",
		Options: opts("H265", "H.265 (high compression)", "H264", "H.264 (low compression)")},
	{Group: "Recording", Prop: "Flicker", Store: "Flicker", Label: "Light frequency (anti-flicker)",
		Options: opts("50HZ", "50 Hz", "55HZ", "55 Hz", "60HZ", "60 Hz")},
	{Group: "Recording", Prop: "VideoClipTime", Store: "VideoClipTime", Label: "Clip length",
		Options: opts("1MIN", "1 minute", "2MIN", "2 minutes", "3MIN", "3 minutes")},
	{Group: "Recording", Prop: "ApkSetMic", Store: "ApkGetMic", Label: "Record audio", Options: onOff},
	{Group: "Recording", Prop: "Timelapse", Store: "Timelapse", Label: "Time-lapse recording", Options: onOff},

	// Parking
	{Group: "Parking", Prop: "ParkMonitoring", Store: "ParkMonitoring", Label: "Parking monitor",
		Options: opts("HIGH", "On, high sensitivity", "LOW", "On, low sensitivity", "OFF", "Off")},
	{Group: "Parking", Prop: "PowerOffDelay", Store: "PowerOffDelay", Label: "Enter parking mode after",
		Options: opts("5MIN", "5 minutes", "10MIN", "10 minutes", "20MIN", "20 minutes", "OFF", "Never")},
	{Group: "Parking", Prop: "ParkingLimitHours", Store: "ParkingLimitHours", Label: "Parking recording limit",
		Help:    "Only on firmware that supports it.",
		Options: opts("2", "2 hours", "4", "4 hours", "8", "8 hours", "12", "12 hours", "24", "24 hours", "0", "Unlimited")},

	// Safety
	{Group: "Safety", Prop: "GSensor", Store: "GSensor", Label: "Collision sensitivity (G-sensor)",
		Options: opts("LEVEL4", "High", "LEVEL2", "Medium", "LEVEL0", "Low", "OFF", "Off")},
	{Group: "Safety", Prop: "ADAS", Store: "ADAS", Label: "Driver assistance (ADAS)",
		Help: "Calibrate from the camera menu first.", Options: onOff},
	{Group: "Safety", Prop: "LDWS", Store: "LDWS", Label: "Lane departure warning", Options: onOff},
	{Group: "Safety", Prop: "FCWS", Store: "FCWS", Label: "Forward collision warning", Options: onOff},
	{Group: "Safety", Prop: "SAG", Store: "SAG", Label: "Car-ahead-moved alert", Options: onOff},
	{Group: "Safety", Prop: "SpeedCamAlert", Store: "SpeedCamAlert", Label: "Speed camera alerts", Options: onOff},

	// Watermark
	{Group: "Watermark", Prop: "SpeedStamp", Store: "SpeedStamp", Label: "Speed watermark", Options: onOff},
	{Group: "Watermark", Prop: "GpsStamp", Store: "GpsStamp", Label: "GPS coordinates watermark", Options: onOff},
	{Group: "Watermark", Prop: "SpeedUnit", Store: "SpeedUnit", Label: "Speed unit",
		Options: opts("km/h", "km/h", "mph", "mph")},
	{Group: "Watermark", Prop: "DateTimeFormat", Store: "DateTimeFormat", Label: "Date format",
		Options: opts("0", "YYYY-MM-DD", "1", "MM-DD-YYYY", "2", "DD-MM-YYYY")},

	// Device
	{Group: "Device", Prop: "LCDPower", Store: "LCDPower", Label: "Screen off after",
		Options: opts("30SEC", "30 seconds", "1MIN", "1 minute", "OFF", "Always on")},
	{Group: "Device", Prop: "ApkSetVol", Store: "ApkGetVol", Label: "Speaker volume",
		Options: opts("VOL10", "High", "VOL7", "Medium", "VOL4", "Low", "OFF", "Off")},
	{Group: "Device", Prop: "VoiceSwitch", Store: "VoiceSwitch", Label: "Voice prompts", Options: onOff},
	{Group: "Device", Prop: "ApkGetSpeechSens", Store: "ApkGetSpeechSens", Label: "Voice control", Options: onOff},
	{Group: "Device", Prop: "BootMusic", Store: "BootMusic", Label: "Startup sound", Options: onOff},
	{Group: "Device", Prop: "ApkSetLanguage", Store: "ApkLanguage", Label: "Camera language",
		Options: opts("English", "English", "Russian", "Русский", "Japanese", "日本語", "Korean", "한국어",
			"Spanish", "Español", "Portuguese", "Português", "SChinese", "简体中文", "TChinese", "繁體中文",
			"Polish", "Polski", "Ukrainian", "Українська", "Thai", "ไทย", "Turkish", "Türkçe")},
	{Group: "Device", Prop: "TimeZone", Store: "TimeZone", Label: "Time zone", Options: timeZones()},
	{Group: "Device", Prop: "ApkPwrOnWifi", Store: "ApkPwrOnWifi", Label: "Wi-Fi on at startup", Options: onOff},
}

func findSetting(prop string) (Setting, bool) {
	for _, s := range settingsSchema {
		if s.Prop == prop {
			return s, true
		}
	}
	return Setting{}, false
}

func (s Setting) allows(v string) bool {
	for _, o := range s.Options {
		if o.Value == v {
			return true
		}
	}
	return false
}
