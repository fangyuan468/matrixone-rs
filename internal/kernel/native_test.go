package kernel

import "testing"

func TestNativeContract(t *testing.T) {
	info, err := Info()
	if err != nil {
		t.Fatal(err)
	}
	if info.ABIMajor != 15 || info.ABIMinor != 0 || info.Version == "" {
		t.Fatalf("invalid native build info: %+v", info)
	}
	if info.FeatureBits != 31 || info.Stage != "local-alpha" {
		t.Fatalf("unexpected local-alpha capabilities: %+v", info)
	}
}
