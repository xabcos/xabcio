// A loopback-only comparison. The Go server is a disposable 1 KiB origin.
package main

import (
	"bytes"
	"fmt"
	"io"
	"net"
	"net/http"
	"sort"
	"sync"
	"sync/atomic"
	"time"
)

var body = bytes.Repeat([]byte("a"), 1024)

func measure(port string, n, workers int) {
	t := &http.Transport{MaxIdleConns: workers, MaxIdleConnsPerHost: workers, MaxConnsPerHost: workers, DisableCompression: true}
	defer t.CloseIdleConnections()
	c := &http.Client{Timeout: time.Second * 3, Transport: t}
	var errors atomic.Int64
	var g sync.WaitGroup
	lat := make([]int64, n)
	start := time.Now()
	for w := 0; w < workers; w++ {
		g.Add(1)
		go func() {
			defer g.Done()
			for i := w; i < n; i += workers {
				r, _ := http.NewRequest("GET", "http://127.0.0.1:"+port+"/v1/check", nil)
				r.Host = "api.example.com"
				start := time.Now()
				resp, e := c.Do(r)
				if e != nil {
					errors.Add(1)
					continue
				}
				b, e := io.ReadAll(resp.Body)
				resp.Body.Close()
				lat[i] = time.Since(start).Microseconds()
				if e != nil || resp.StatusCode != 200 || !bytes.Equal(b, body) {
					errors.Add(1)
				}
			}
		}()
	}
	g.Wait()
	spent := time.Since(start)
	sort.Slice(lat, func(i, j int) bool { return lat[i] < lat[j] })
	fmt.Printf("%s n=%d c=%d err=%d rps=%.0f p50=%dus p95=%dus p99=%dus\n", port, n, workers, errors.Load(), float64(n)/spent.Seconds(), lat[n/2], lat[n*95/100], lat[n*99/100])
	if errors.Load() != 0 {
		panic("unexpected upstream response or failed request")
	}
}
func main() {
	l, err := net.Listen("tcp4", "127.0.0.1:28443")
	if err != nil {
		panic(err)
	}
	defer l.Close()
	go http.Serve(l, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Host != "api.example.com" || r.URL.Path != "/v1/check" {
			http.Error(w, "bad", 400)
			return
		}
		w.Write(body)
	}))
	// Allow one full TCP health check interval before warm-up.
	time.Sleep(11 * time.Second)
	for _, p := range []string{"28181", "28182"} {
		measure(p, 3000, 32)
	}
	for i := 0; i < 6; i++ {
		ports := []string{"28182", "28181"}
		if i%2 != 0 {
			ports[0], ports[1] = ports[1], ports[0]
		}
		for _, p := range ports {
			measure(p, 100000, 32)
		}
	}
}
