package main

import (
	"context"
	"errors"
	"net"
	"sync"
	"testing"
	"time"
)

func mockSession(t *testing.T) (uint64, *session) {
	t.Helper()
	id := allocate()
	t.Cleanup(func() { _ = release(id) })
	s := lookup(id)
	_, count, err := s.start(startParams{Driver: "netbird", DriverConfig: []byte(`{"mock_loopback":true}`)})
	if err != nil || count != 1 {
		t.Fatalf("start count=%d err=%v", count, err)
	}
	return id, s
}

func TestCancellationInterruptsReadersAndWaitsForOutstandingCalls(t *testing.T) {
	id, s := mockSession(t)
	ready := make(chan struct{})
	interrupted := make(chan error, 1)
	resume := make(chan struct{})
	go func() {
		s.mu.RLock()
		defer s.mu.RUnlock()
		close(ready)
		var buf [1024]byte
		_, _, err := s.engine.packets[0].ReadFrom(buf[:])
		interrupted <- err
		<-resume
	}()
	<-ready
	done := make(chan error, 1)
	go func() { done <- release(id) }()
	select {
	case err := <-interrupted:
		if !errors.Is(err, net.ErrClosed) {
			t.Errorf("unexpected read result: %v", err)
		}
	case <-time.After(3 * time.Second):
		close(resume)
		t.Fatal("UDP read was not interrupted")
	}
	select {
	case <-done:
		t.Error("release returned with an active reader")
	default:
	}
	close(resume)
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if lookup(id) != nil {
		t.Fatal("released id still registered")
	}
	if err := release(id); err != nil {
		t.Fatal(err)
	}
}

func TestConcurrentCancelAndExit(t *testing.T) {
	for range 50 {
		id := BraidGoNew()
		s := lookup(uint64(id))
		if s == nil {
			t.Fatal("missing session")
		}
		var wg sync.WaitGroup
		wg.Go(func() {
			_, _, _ = s.start(startParams{Driver: "tailscale", DriverConfig: []byte(`{"mock_loopback":true}`)})
		})
		for range 8 {
			wg.Go(func() { BraidGoCancel(id) })
		}
		wg.Go(func() {
			if BraidGoRelease(id) != 0 {
				t.Error("release failed")
			}
		})
		wg.Wait()
		if lookup(uint64(id)) != nil || s.ctx.Err() != context.Canceled {
			t.Fatal("cancelled session still active")
		}
		if BraidGoRead(id, 0, nil, 0, nil) != closed || BraidGoWrite(id, nil, 0, nil) != closed || BraidGoQuery(id, 0, nil, 0) != closed {
			t.Fatal("stale id accepted")
		}
	}
}

func TestStateLeaseSurvivesUnconfirmedShutdown(t *testing.T) {
	id, s := mockSession(t)
	dir := t.TempDir()
	if err := s.claim(dir); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { stateDirs.Delete(s.dir) })
	if err := new(session).claim(dir); err == nil {
		t.Fatal("same directory accepted twice")
	}
	s.engine.shutdown = func() error { return errors.New("simulated teardown failure") }
	if err := release(id); err == nil {
		t.Fatal("shutdown error suppressed")
	}
	if err := new(session).claim(dir); err == nil {
		t.Fatal("unconfirmed directory was reused")
	}
}

func TestQueryFailureClearsHints(t *testing.T) {
	_, s := mockSession(t)
	s.engine.status = func(context.Context) (snapshot, error) { return snapshot{}, errors.New("private-marker") }
	got, err := s.query()
	if err == nil || err.Error() != "engine status unavailable" || got.Online || len(*s.relays.Load()) != 0 {
		t.Fatal("unsafe or stale result after engine failure")
	}
}

func TestOverlayAddressChangeEndsOnlyAffectedSession(t *testing.T) {
	_, s := mockSession(t)
	_, other := mockSession(t)
	s.engine.status = func(context.Context) (snapshot, error) { return snapshot{addressChanged: true}, nil }
	st, err := s.query()
	if err != nil || st.Online || s.ctx.Err() == nil || other.ctx.Err() != nil {
		t.Fatal("address change did not isolate the old listener")
	}
}

func TestFailedOpenAndPanicCleanup(t *testing.T) {
	id := BraidGoNew()
	s := lookup(uint64(id))
	_, _, err := s.start(startParams{Driver: "netbird", DriverConfig: []byte(`{"mock_loopback":"bad"}`)})
	if err == nil {
		t.Fatal("invalid configuration accepted")
	}
	if BraidGoRelease(id) != 0 || lookup(uint64(id)) != nil {
		t.Fatal("partial startup leaked")
	}

	id = BraidGoNew()
	s = lookup(uint64(id))
	_, _, err = s.start(startParams{Driver: "netbird", DriverConfig: []byte(`{"mock_loopback":true}`)})
	if err != nil {
		t.Fatal(err)
	}
	s.engine.shutdown = func() error { panic("private-marker") }
	if BraidGoRelease(id) != internalError || lookup(uint64(id)) != nil {
		t.Fatal("uncaught teardown failure")
	}
}
