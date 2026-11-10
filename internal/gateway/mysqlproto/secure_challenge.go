package server

import "crypto/rand"

// Use the same non-NUL byte range as go-mysql's RandomBuf, with uniform
// rejection sampling from crypto/rand for both handshake and auth switch.
func secureChallenge() ([]byte, error) {
	challenge := make([]byte, 20)
	var sample [32]byte
	for filled := 0; filled < len(challenge); {
		if _, err := rand.Read(sample[:]); err != nil {
			return nil, err
		}
		for _, value := range sample {
			if value >= 194 {
				continue
			}
			challenge[filled] = 30 + value%97
			filled++
			if filled == len(challenge) {
				break
			}
		}
	}
	return challenge, nil
}
