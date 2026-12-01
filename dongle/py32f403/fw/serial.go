package main

import "errors"

var errInvalidUID = errors.New("PY32F403: invalid factory unique ID")

func serialFromUID(uid []byte) (string, error) {
	if len(uid) != 12 {
		return "", errInvalidUID
	}
	var serial [24]byte
	const digits = "0123456789ABCDEF"
	var combinedOr byte
	combinedAnd := byte(0xff)
	for i, b := range uid {
		combinedOr |= b
		combinedAnd &= b
		serial[2*i], serial[2*i+1] = digits[b>>4], digits[b&15]
	}
	if combinedOr == 0 || combinedAnd == 0xff {
		return "", errInvalidUID
	}
	return string(serial[:]), nil
}
