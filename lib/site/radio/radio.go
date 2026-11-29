// Package radio adapts an RF dongle to the BleRiot hub and node radio
// interfaces. It is transport-agnostic: a Dongle is any single-channel RF
// endpoint that can Send and Receive whole packets.
package radio

import (
	"context"
	"errors"
	"time"

	"github.com/burgrp/bleriot/lib/shared/protocol"
)

// pollInterval is how often the hub receive loop checks the dongle for an
// inbound packet. The hub is the master in every transaction, so replies arrive
// well within the engine's per-attempt timeout; a short interval keeps latency
// low for dongles without a packet-ready signal (e.g. the MCP2210 has no interrupt
// line wired to the host).
const pollInterval = time.Millisecond

// Dongle is one RF endpoint: a radio brought up on a single channel and receive
// address, reachable over some host transport. Implementations serialise their
// own access as needed. Receive is non-blocking; Close releases the dongle and
// any underlying device.
type Dongle interface {
	// Send transmits payload to dst. It blocks until transmission completes.
	Send(dst [4]byte, payload []byte) error
	// Receive copies at most one received packet into buf and reports how many
	// bytes were written and whether a packet was available. It never blocks.
	Receive(buf []byte) (n int, ok bool)
	// ReplyGuard reports the reply turnaround guard (lib/README.md §6) the hub must
	// ask nodes to wait before answering a request sent through this dongle, so a
	// slow half-duplex dongle has switched back to receive in time. It is a
	// per-endpoint constant.
	ReplyGuard() time.Duration
	// Close releases the dongle (and any underlying device).
	Close() error
}

// ReceiveErrorDongle optionally extends Dongle with receive-side transport
// errors. Reconnecting uses it to replace a failed physical device while
// retaining source compatibility with Dongle implementations that can only
// report packets or no packet.
type ReceiveErrorDongle interface {
	Dongle
	ReceiveWithError(buf []byte) (n int, ok bool, err error)
}

// ReceiveNotifier wakes the receive loop when a packet or transport error arrives.
// A nil channel leaves the polling fallback active.
type ReceiveNotifier interface {
	ReceiveReady() <-chan struct{}
}

// GuardedDongle checks the encoded guard against the device used for Send.
type GuardedDongle interface {
	SendWithGuard(dst [4]byte, payload []byte, guard time.Duration) error
}

var ErrGuardChanged = errors.New("radio: replacement dongle needs a longer reply guard")

// Radio adapts a Dongle to the hub engine's Radio interface (Send / Received):
// it runs a receive loop that polls the dongle and forwards each complete packet
// on a channel.
type Radio struct {
	d    Dongle
	in   chan [protocol.PacketLen]byte
	done chan struct{}
}

// New starts a receive loop over d that runs until ctx is cancelled, at which
// point it closes the dongle and the Received channel. The returned Radio
// satisfies the engine's Radio interface.
func New(ctx context.Context, d Dongle) *Radio {
	r := &Radio{
		d:    d,
		in:   make(chan [protocol.PacketLen]byte, 16),
		done: make(chan struct{}),
	}
	go r.recvLoop(ctx)
	return r
}

// Send transmits payload to dst.
func (r *Radio) Send(dst [4]byte, payload []byte) error {
	return r.d.Send(dst, payload)
}

func (r *Radio) SendWithGuard(dst [4]byte, payload []byte, guard time.Duration) error {
	if d, ok := r.d.(GuardedDongle); ok {
		return d.SendWithGuard(dst, payload, guard)
	}
	if r.d.ReplyGuard() > guard {
		return ErrGuardChanged
	}
	return r.d.Send(dst, payload)
}

// ReplyGuard reports the dongle's reply turnaround guard (lib/README.md §6),
// forwarded to the engine so it can ask nodes to defer their replies accordingly.
func (r *Radio) ReplyGuard() time.Duration { return r.d.ReplyGuard() }

func (r *Radio) MaxReplyGuard() time.Duration {
	if d, ok := r.d.(interface{ MaxReplyGuard() time.Duration }); ok {
		return d.MaxReplyGuard()
	}
	return r.d.ReplyGuard()
}

// Received returns the channel of inbound packets. It is closed once ctx (passed
// to New) is cancelled.
func (r *Radio) Received() <-chan [protocol.PacketLen]byte {
	return r.in
}

// Done returns a channel that is closed once the receive loop has exited and the
// dongle has been closed (after the ctx passed to New is cancelled). Callers that
// reuse the underlying device should wait on it before re-opening, to avoid
// overlapping sessions on the same hardware.
func (r *Radio) Done() <-chan struct{} {
	return r.done
}

// recvLoop polls the dongle for received packets and forwards complete ones,
// closing the dongle and the inbound channel when ctx is cancelled.
func (r *Radio) recvLoop(ctx context.Context) {
	defer close(r.done)
	defer close(r.in)
	defer r.d.Close()
	ticker := time.NewTicker(pollInterval)
	defer ticker.Stop()
	var ready <-chan struct{}
	if d, ok := r.d.(ReceiveNotifier); ok {
		ready = d.ReceiveReady()
	}
	buf := make([]byte, protocol.PacketLen)
	for {
		notified := false
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		case <-ready:
			notified = true
		}
		for {
			if ctx.Err() != nil {
				return
			}
			n, ok := r.d.Receive(buf)
			if !ok {
				break
			}
			if n != protocol.PacketLen {
				if !notified {
					break
				}
				continue
			}
			var pkt [protocol.PacketLen]byte
			copy(pkt[:], buf)
			select {
			case r.in <- pkt:
			case <-ctx.Done():
				return
			}
			if !notified {
				break
			}
		}
	}
}
