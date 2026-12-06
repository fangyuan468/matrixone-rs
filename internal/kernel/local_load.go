package kernel

import (
	"context"
	"errors"
)

// LocalInfile validates a local load and returns its client-side filename.
func (s *Session) LocalInfile(ctx context.Context, sql string) (*string, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	s.callMu.Lock()
	defer s.callMu.Unlock()
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return nil, errors.New("session is closed")
	}
	if err := call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil); err != nil {
		s.stateMu.Unlock()
		return nil, err
	}
	s.stateMu.Unlock()
	stop := make(chan struct{})
	done := make(chan struct{})
	go func() {
		defer close(done)
		select {
		case <-ctx.Done():
			_ = s.Cancel()
		case <-stop:
		}
	}()
	var result struct {
		Path *string `json:"path"`
	}
	err := call(map[string]any{"op": "local_inspect", "handle": s.handle, "sql": sql}, &result)
	close(stop)
	<-done
	return result.Path, err
}

// ExecuteLocal forwards bounded chunks while native execution consumes them.
func (s *Session) ExecuteLocal(ctx context.Context, sql string, receive func(func([]byte) error) error) (Reply, error) {
	var reply Reply
	if err := ctx.Err(); err != nil {
		return reply, err
	}
	s.callMu.Lock()
	defer s.callMu.Unlock()
	if err := ctx.Err(); err != nil {
		return reply, err
	}
	s.stateMu.Lock()
	if s.closed {
		s.stateMu.Unlock()
		return reply, errors.New("session is closed")
	}
	if err := call(map[string]any{"op": "reset_cancel", "handle": s.handle}, nil); err != nil {
		s.stateMu.Unlock()
		return reply, err
	}
	s.stateMu.Unlock()
	var opened struct {
		Stream uint64 `json:"stream"`
	}
	if err := call(map[string]any{"op": "local_start"}, &opened); err != nil {
		return reply, err
	}
	defer call(map[string]any{"op": "local_abort", "stream": opened.Stream}, nil)
	done := make(chan error, 1)
	go func() {
		err := call(map[string]any{"op": "local_execute", "handle": s.handle, "stream": opened.Stream, "sql": sql}, &reply)
		if err == nil {
			err = s.drain(ctx, &reply)
		}
		done <- err
	}()
	stop := make(chan struct{})
	watchDone := make(chan struct{})
	go func() {
		defer close(watchDone)
		select {
		case <-ctx.Done():
			_ = s.Cancel()
		case <-stop:
		}
	}()
	readErr := receive(func(data []byte) error {
		values := make([]int, len(data))
		for i, b := range data {
			values[i] = int(b)
		}
		return call(map[string]any{"op": "local_chunk", "stream": opened.Stream, "data": values}, nil)
	})
	if readErr == nil {
		readErr = call(map[string]any{"op": "local_finish", "stream": opened.Stream}, nil)
	} else {
		_ = call(map[string]any{"op": "local_abort", "stream": opened.Stream}, nil)
	}
	err := <-done
	close(stop)
	<-watchDone
	if err != nil {
		return reply, err
	}
	return reply, readErr
}
