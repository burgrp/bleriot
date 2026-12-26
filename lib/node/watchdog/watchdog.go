// Package watchdog resets the MCU when the firmware hangs.
//
// The generated main function calls Start before the board firmware runs, and
// node.Node.Poll calls Feed. Board firmware needs this package only to call
// Feed during an operation that can take longer than Timeout.
package watchdog

import "time"

// Timeout is the longest permitted time between two feeds. It also limits the
// time from Start to the first Poll.
const Timeout = 5 * time.Second
