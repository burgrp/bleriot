package main

import (
	"errors"
	"time"

	"github.com/burgrp/bleriot/lib/shared/config"
	"github.com/burgrp/bleriot/lib/shared/dongle"
	"github.com/burgrp/bleriot/lib/shared/protocol"
)

type packetRadio interface {
	Configure(channel uint8, sf config.SpreadFactor, address [4]byte) error
	Send(address [4]byte, payload []byte) error
}

type controller struct {
	radio      packetRadio
	configured bool
}

func (c *controller) handle(data []byte) dongle.Frame {
	req, err := dongle.Decode(data)
	if err != nil {
		status := dongle.StatusInvalid
		if errors.Is(err, dongle.ErrVersion) {
			status = dongle.StatusVersion
		}
		return dongle.Frame{Kind: dongle.Fault, Status: status}
	}
	response := dongle.Frame{Kind: req.Kind | dongle.Response, Sequence: req.Sequence}
	if req.Sequence == 0 || req.Status != dongle.StatusOK {
		response.Status = dongle.StatusInvalid
		return response
	}
	switch req.Kind {
	case dongle.Hello:
		if req.Len != 0 {
			response.Status = dongle.StatusInvalid
			break
		}
		c.configured = false
		response.Len = dongle.HelloLen
		copy(response.Payload[:4], dongle.HelloSignature)
		response.Payload[4] = protocol.PacketLen
		response.Payload[5] = byte(dongle.ReplyGuard / time.Millisecond)
	case dongle.Configure:
		var address [4]byte
		copy(address[:], req.Payload[2:6])
		if req.Len != 6 || req.Payload[0] > 83 || req.Payload[1] > byte(config.SpreadFactorS2) || address == ([4]byte{}) {
			response.Status = dongle.StatusInvalid
			break
		}
		c.configured = false
		if err := c.radio.Configure(req.Payload[0], config.SpreadFactor(req.Payload[1]), address); err != nil {
			response.Status = dongle.StatusRadio
			break
		}
		c.configured = true
	case dongle.Transmit:
		if req.Len != 4+protocol.PacketLen {
			response.Status = dongle.StatusInvalid
			break
		}
		if !c.configured {
			response.Status = dongle.StatusNotConfigured
			break
		}
		var address [4]byte
		copy(address[:], req.Payload[:4])
		if err := c.radio.Send(address, req.Payload[4:req.Len]); err != nil {
			c.configured = false
			response.Status = dongle.StatusRadio
		}
	default:
		response.Status = dongle.StatusInvalid
	}
	return response
}
