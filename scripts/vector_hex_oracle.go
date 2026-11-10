//go:build ignore

// Generate deterministic hexadecimal inputs and Go's ParseFloat results.
// This is run explicitly by the ignored Rust differential test.
package main

import (
	"bufio"
	"fmt"
	"math"
	"math/rand"
	"os"
	"strconv"
	"strings"
)

func main() {
	out := bufio.NewWriter(os.Stdout)
	defer out.Flush()
	emit := func(s string) {
		fmt.Fprint(out, s, "\t")
		for _, bits := range []int{32, 64} {
			v, err := strconv.ParseFloat(s, bits)
			if err != nil || math.IsNaN(v) || math.IsInf(v, 0) {
				fmt.Fprint(out, "error")
			} else if bits == 32 {
				fmt.Fprintf(out, "%08x", math.Float32bits(float32(v)))
			} else {
				fmt.Fprintf(out, "%016x", math.Float64bits(v))
			}
			if bits == 32 {
				fmt.Fprint(out, "\t")
			}
		}
		fmt.Fprintln(out)
	}
	for _, s := range []string{
		"0x1p2", "-0x0p0", "+0X_1.2_0P+1_0", "0x1.000001p0", "0x1.000003p0",
		"0x1.00000100000001p0", "0x1.00000000000008p0", "0x1.000000000000080001p0",
		"0x1p-149", "0x1p-150", "0x1.000001p-150", "0x1p-1074", "0x1p-1075",
		"0x1.0000000000001p-1075", "-0x0p999999999999999999999", "0x1p-999999999999999999999",
		"0x1p999999999999999999999", "0x1", "0x.p1", "0x__1p0", "0x1_p0", "0x1p_1",
		"0x1p1_", "0x1p+", "0x1p-", "0x1p+_1", "0x1._0p0", "0x.1p0", "0x1.p0",
		"0x1p0x0", "--0x1p0", "0x1p0.0", "0x1p١", "0x" + strings.Repeat("f", 60000) + "p-99999",
		"0x" + strings.Repeat("0", 59990) + "1p-1", "0x1p" + strings.Repeat("9", 60000),
	} {
		emit(s)
	}
	r := rand.New(rand.NewSource(20261110))
	const hex = "0123456789abcdefABCDEF"
	for i := 0; i < 100000; i++ {
		var s strings.Builder
		if n := r.Intn(6); n == 0 {
			s.WriteByte('-')
		} else if n == 1 {
			s.WriteByte('+')
		}
		s.WriteString([]string{"0x", "0X"}[r.Intn(2)])
		if r.Intn(8) == 0 {
			s.WriteByte('_')
		}
		n := 1 + r.Intn(70)
		dot := r.Intn(n + 2)
		for j := 0; j < n; j++ {
			if j == dot {
				s.WriteByte('.')
			} else if j > 0 && r.Intn(12) == 0 {
				s.WriteByte('_')
			}
			s.WriteByte(hex[r.Intn(len(hex))])
		}
		if dot == n {
			s.WriteByte('.')
		}
		s.WriteByte([]byte{'p', 'P'}[r.Intn(2)])
		exponent := r.Intn(5001) - 2500
		if r.Intn(12) == 0 {
			exponent = r.Intn(200001) - 100000
		}
		if exponent >= 0 && r.Intn(2) == 0 {
			s.WriteByte('+')
		}
		s.WriteString(strconv.Itoa(exponent))
		v := s.String()
		if r.Intn(8) == 0 {
			pos := r.Intn(len(v) + 1)
			v = v[:pos] + "_" + v[pos:]
		}
		emit(v)
	}
}
