package gateway

import (
	"encoding/hex"
	"errors"
	"strings"
	"unicode/utf8"
)

// Client-side interpolation places arbitrary bytes in a _binary string. Keep
// the JSON/native SQL contract UTF-8 without replacing those bytes with U+FFFD.
func normalizeBinaryQuery(query string) (string, error) {
	if utf8.ValidString(query) {
		return query, nil
	}
	input := []byte(query)
	output := make([]byte, 0, len(input))
	var quote byte
	lineComment, blockComment := false, false
	for i := 0; i < len(input); {
		current := input[i]
		if lineComment {
			output = append(output, current)
			i++
			if current == '\n' {
				lineComment = false
			}
			continue
		}
		if blockComment {
			output = append(output, current)
			i++
			if current == '*' && i < len(input) && input[i] == '/' {
				output = append(output, '/')
				i++
				blockComment = false
			}
			continue
		}
		if quote != 0 {
			output = append(output, current)
			i++
			if current == '\\' && quote != '`' && i < len(input) {
				output = append(output, input[i])
				i++
				continue
			}
			if current == quote {
				if quote != '`' && i < len(input) && input[i] == quote {
					output = append(output, input[i])
					i++
				} else {
					quote = 0
				}
			}
			continue
		}
		if current == '#' || (current == '-' && i+1 < len(input) && input[i+1] == '-') {
			lineComment = true
			output = append(output, current)
			i++
			continue
		}
		if current == '/' && i+1 < len(input) && input[i+1] == '*' {
			blockComment = true
			output = append(output, current)
			i++
			continue
		}
		if current == '\'' || current == '"' || current == '`' {
			quote = current
			output = append(output, current)
			i++
			continue
		}
		if i+8 <= len(input) && strings.EqualFold(string(input[i:i+7]), "_binary") &&
			input[i+7] == '\'' && (i == 0 || !sqlIdentifierByte(input[i-1])) {
			value, next, ok := decodeBinaryString(input, i+8)
			if !ok {
				return "", errors.New("unterminated binary string literal")
			}
			output = append(output, 'X', '\'')
			output = hex.AppendEncode(output, value)
			output = append(output, '\'')
			i = next
			continue
		}
		output = append(output, current)
		i++
	}
	if !utf8.Valid(output) {
		return "", errors.New("SQL must be UTF-8 outside binary string literals")
	}
	return string(output), nil
}

func sqlIdentifierByte(value byte) bool {
	return value == '_' || value == '$' || value >= 0x80 ||
		(value >= '0' && value <= '9') || (value >= 'A' && value <= 'Z') ||
		(value >= 'a' && value <= 'z')
}

func decodeBinaryString(input []byte, start int) ([]byte, int, bool) {
	value := make([]byte, 0, len(input)-start)
	for i := start; i < len(input); i++ {
		switch input[i] {
		case '\'':
			if i+1 < len(input) && input[i+1] == '\'' {
				value = append(value, '\'')
				i++
				continue
			}
			return value, i + 1, true
		case '\\':
			if i+1 >= len(input) {
				return nil, 0, false
			}
			i++
			escaped := input[i]
			switch escaped {
			case '0':
				escaped = 0
			case 'a':
				escaped = 7
			case 'b':
				escaped = 8
			case 'f':
				escaped = 12
			case 'n':
				escaped = '\n'
			case 'r':
				escaped = '\r'
			case 't':
				escaped = '\t'
			case 'Z':
				escaped = 0x1a
			}
			value = append(value, escaped)
		default:
			value = append(value, input[i])
		}
	}
	return nil, 0, false
}
