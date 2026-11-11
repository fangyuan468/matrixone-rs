// Isolated approximation of the pinned MO wrappers using the Go math package.
// It is not an MO server or a replacement for the official SQL runner.
package main

import (
	"bufio"
	"fmt"
	"math"
	"os"
	"strconv"
	"strings"
)

func number(fields []string, index int) (float64, bool) {
	if len(fields) <= index || fields[index] == "NULL" {
		return 0, false
	}
	v, err := strconv.ParseFloat(fields[index], 64)
	if err != nil {
		panic(err)
	}
	return v, true
}

func main() {
	scanner := bufio.NewScanner(os.Stdin)
	for scanner.Scan() {
		fields := strings.Split(scanner.Text(), "\t")
		a, oka := number(fields, 1)
		b, okb := number(fields, 2)
		var v float64
		valid := true
		switch fields[0] {
		case "pi":
			v = math.Pi
		case "ln":
			valid = oka && a > 0
			v = math.Log(a)
		case "log2":
			valid = oka && a > 0
			v = math.Log2(a)
		case "log10":
			valid = oka && a > 0
			v = math.Log10(a)
		case "log":
			valid = oka && okb && a > 0 && a != 1 && b > 0
			v = math.Log(b) / math.Log(a)
		case "exp":
			valid = oka
			v = math.Exp(a)
			if valid && math.IsInf(v, 0) {
				fmt.Println("OVERFLOW")
				continue
			}
		case "pow":
			valid = oka && okb
			v = math.Pow(a, b)
		default:
			panic("unknown operation")
		}
		switch {
		case !valid:
			fmt.Println("NULL")
		case math.IsNaN(v):
			fmt.Println("NAN")
		case math.IsInf(v, 1):
			fmt.Println("+INF")
		case math.IsInf(v, -1):
			fmt.Println("-INF")
		default:
			fmt.Printf("%016x\n", math.Float64bits(v))
		}
	}
	if err := scanner.Err(); err != nil {
		panic(err)
	}
}
