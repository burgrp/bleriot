//go:build machine.watchdog

package watchdog

import (
	"machine"
	mcu "machine/watchdog"
	"time"
)

// Start starts the hardware watchdog. Only a reset stops it.
func Start() {
	if machine.ResetReason() == machine.ResetWatchdog {
		println("watchdog: restarted after a hang")
	}
	err := mcu.Configure(mcu.Config{TimeoutMillis: uint32(Timeout / time.Millisecond)})
	if err == nil {
		err = mcu.Start()
	}
	if err != nil {
		println("watchdog: failed to start:", err.Error())
	}
}

// Feed restarts the timeout.
func Feed() {
	mcu.Update()
}
