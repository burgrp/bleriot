//go:build !machine.watchdog

package watchdog

// Start reports that TinyGo has no watchdog driver for this MCU.
func Start() {
	println("watchdog: not supported on this MCU")
}

// Feed does nothing.
func Feed() {}
