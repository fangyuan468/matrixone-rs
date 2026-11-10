package kernel

import "testing"

func TestNativeContract(t *testing.T) {
	info, err := Info()
	if err != nil {
		t.Fatal(err)
	}
	if info.ABIMajor != 1 || info.Version == "" {
		t.Fatalf("invalid native build info: %+v", info)
	}
	if info.FeatureBits != 0 || info.Stage != "architecture" {
		t.Fatalf("unfinished database capabilities advertised: %+v", info)
	}
}
