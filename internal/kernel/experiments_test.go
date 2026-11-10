//go:build experiments

package kernel

import (
	"fmt"
	"math"
	"runtime"
	"sync"
	"testing"
	"time"
)

func TestLabSum(t *testing.T) {
	for _, tc := range []struct {
		values []uint64
		want   uint64
	}{
		{nil, 0}, {[]uint64{math.MaxUint64, 2}, 1}, {[]uint64{1, 2, 3}, 6},
	} {
		if got := labSum(tc.values); got != tc.want {
			t.Fatalf("got %d want %d", got, tc.want)
		}
	}
}

func TestLabCancelAndLifecycle(t *testing.T) {
	for range 32 {
		op := newLabOperation()
		done := make(chan error, 1)
		go func() {
			cancelled, err := op.run(math.MaxUint64)
			if err == nil && !cancelled {
				err = fmt.Errorf("operation completed without cancellation")
			}
			done <- err
		}()
		deadline := time.Now().Add(time.Second)
		for !op.started() {
			if time.Now().After(deadline) {
				op.cancel()
				t.Fatal("worker did not enter Rust")
			}
			runtime.Gosched()
		}
		start := time.Now()
		op.cancel()
		select {
		case err := <-done:
			if err != nil {
				t.Fatal(err)
			}
		case <-time.After(time.Second):
			t.Fatal("native cancellation timed out")
		}
		t.Logf("cancel_return_us=%d", time.Since(start).Microseconds())
		var wg sync.WaitGroup
		for range 4 {
			wg.Go(func() { op.cancel(); op.close() })
		}
		wg.Wait()
		if _, err := op.run(1); err == nil {
			t.Fatal("closed operation accepted")
		}
	}
}

var labSink uint64

func TestLabCloseCancelsActiveRun(t *testing.T) {
	op := newLabOperation()
	defer op.close()
	done := make(chan error, 1)
	go func() {
		cancelled, err := op.run(math.MaxUint64)
		if err == nil && !cancelled {
			err = fmt.Errorf("close failed to cancel")
		}
		done <- err
	}()
	deadline := time.Now().Add(time.Second)
	for !op.started() {
		if time.Now().After(deadline) {
			t.Fatal("worker did not enter Rust")
		}
		runtime.Gosched()
	}
	closed := make(chan struct{})
	go func() { op.close(); close(closed) }()
	select {
	case <-closed:
	case <-time.After(time.Second):
		t.Fatal("close blocked on active run")
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func BenchmarkLabSum(b *testing.B) {
	for _, batch := range []int{1, 1024, 8192} {
		values := make([]uint64, batch)
		for i := range values {
			values[i] = uint64(i + 1)
		}
		want := uint64(batch * (batch + 1) / 2)
		if labSum(values) != want {
			b.Fatal("sum mismatch")
		}
		b.Run(fmt.Sprintf("FFI/batch=%d", batch), func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				labSink = labSum(values)
			}
			b.ReportMetric(float64(b.Elapsed().Nanoseconds())/float64(b.N)/float64(batch), "ns/row")
		})
		b.Run(fmt.Sprintf("Go/batch=%d", batch), func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				var sum uint64
				for _, v := range values {
					sum += v
				}
				labSink = sum
			}
			b.ReportMetric(float64(b.Elapsed().Nanoseconds())/float64(b.N)/float64(batch), "ns/row")
		})
	}
}
