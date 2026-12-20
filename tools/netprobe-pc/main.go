// SPIKE, not for release: the PC side of the network play probe (stage 0). It serves one file over HTTP with Range
// requests (GET /f, port 8096, private IPv4 peers only), asks MaxPack for the console to measure reading it
// (GET /api/netprobe, with the pairing code), prints a summary and saves the console's JSON beside it.
//
//	maxpack-netprobe <file> <console IPv4> <pairing code> [label] [local file on the console to compare]
package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"strings"
	"sync/atomic"
	"time"
)

const port = 8096

var served atomic.Int64

func main() {
	if len(os.Args) < 4 {
		fmt.Println("Uso: maxpack-netprobe <archivo .p5z> <IP de la PS5> <código de emparejamiento> [etiqueta] [archivo en la consola para comparar]")
		fmt.Println(`Ejemplo: maxpack-netprobe "K:\Juegos\Hades II [PPSA01234].p5z" 192.168.1.50 123456 sin-juego /mnt/usb0/homebrew/juego.p5z`)
		os.Exit(2)
	}
	path, consoleIP, code := os.Args[1], os.Args[2], os.Args[3]
	label := "prueba"
	if len(os.Args) > 4 {
		label = os.Args[4]
	}
	local := ""
	if len(os.Args) > 5 {
		local = os.Args[5]
	}
	if net.ParseIP(consoleIP).To4() == nil {
		fail("la IP de la PS5 no es una IPv4: %s", consoleIP)
	}
	f, err := os.Open(path)
	if err != nil {
		fail("no se puede abrir el archivo: %v", err)
	}
	st, err := f.Stat()
	if err != nil || st.IsDir() || st.Size() < 16<<20 {
		fail("el archivo tiene que ser un archivo de 16 MiB o más")
	}

	// The address of this PC the console reaches (the interface the route to the console uses).
	probe, err := net.Dial("udp4", net.JoinHostPort(consoleIP, "8095"))
	if err != nil {
		fail("no hay ruta hasta la PS5: %v", err)
	}
	pcIP := probe.LocalAddr().(*net.UDPAddr).IP.String()
	probe.Close()

	ln, err := net.Listen("tcp4", fmt.Sprintf("0.0.0.0:%d", port))
	if err != nil {
		fail("no se puede abrir el puerto %d: %v", port, err)
	}
	mux := http.NewServeMux()
	mux.HandleFunc("/f", func(w http.ResponseWriter, r *http.Request) {
		host, _, _ := net.SplitHostPort(r.RemoteAddr)
		ip := net.ParseIP(host)
		if ip == nil || !(ip.IsPrivate() || ip.IsLoopback()) {
			http.Error(w, "forbidden", http.StatusForbidden)
			return
		}
		cw := &counter{ResponseWriter: w}
		// A section reader per request: reads at offsets, so parallel requests never share a file position.
		http.ServeContent(cw, r, "f", st.ModTime(), io.NewSectionReader(f, 0, st.Size()))
	})
	go http.Serve(ln, mux)

	fmt.Printf("Sirviendo %s (%.2f GB) en http://%s:%d/f\n", st.Name(), float64(st.Size())/1e9, pcIP, port)
	fmt.Printf("Pidiendo a la PS5 (%s) que mida. Tarda un minuto o dos; no toques nada.\n", consoleIP)

	q := url.Values{}
	q.Set("host", pcIP)
	q.Set("port", fmt.Sprint(port))
	q.Set("size", fmt.Sprint(st.Size()))
	if local != "" {
		q.Set("local", local)
	}
	req, _ := http.NewRequest("GET", fmt.Sprintf("http://%s:8095/api/netprobe?%s", consoleIP, q.Encode()), nil)
	req.Header.Set("X-MaxPack-Code", code)
	client := &http.Client{Timeout: 10 * time.Minute}
	began := time.Now()
	resp, err := client.Do(req)
	if err != nil {
		fail("la PS5 no contesta: %v", err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()

	name := fmt.Sprintf("netprobe-%s-%s.json", label, time.Now().Format("20060102-150405"))
	_ = os.WriteFile(name, body, 0o644)
	if resp.StatusCode != 200 {
		fail("la PS5 contestó %d: %s", resp.StatusCode, strings.TrimSpace(string(body)))
	}
	fmt.Printf("Hecho en %.0f s; el PC envió %.0f MB. Resultado guardado en %s\n\n", time.Since(began).Seconds(),
		float64(served.Load())/1e6, name)
	summary(body)
}

type counter struct {
	http.ResponseWriter
}

func (c *counter) Write(p []byte) (int, error) {
	n, err := c.ResponseWriter.Write(p)
	served.Add(int64(n))
	return n, err
}

type latency struct {
	P50 float64 `json:"p50_ms"`
	P95 float64 `json:"p95_ms"`
	Max float64 `json:"max_ms"`
}

type run struct {
	Block    int      `json:"block_kib"`
	Parallel int      `json:"parallel"`
	MBs      float64  `json:"mb_s"`
	Latency  *latency `json:"latency"`
	Errors   int      `json:"errors"`
	First    *string  `json:"first_error"`
}

func summary(body []byte) {
	var r struct {
		Small struct {
			Latency *latency `json:"latency"`
			Error   *string  `json:"error"`
		} `json:"small_reads"`
		Network []run `json:"network"`
		Local   *struct {
			Runs  []run   `json:"runs"`
			Error *string `json:"error"`
		} `json:"local"`
		Loopback struct {
			Runs []run `json:"runs"`
		} `json:"loopback"`
	}
	if err := json.Unmarshal(body, &r); err != nil {
		fmt.Println("(no se pudo leer el resultado; está en el archivo)")
		return
	}
	if l := r.Small.Latency; l != nil {
		fmt.Printf("Lectura pequeña (4 KiB): mitad de las veces %.2f ms, casi siempre menos de %.2f ms, peor %.2f ms\n\n", l.P50, l.P95, l.Max)
	}
	print := func(title string, runs []run) {
		fmt.Println(title)
		for _, x := range runs {
			line := fmt.Sprintf("  bloques de %4d KiB, %d a la vez: %7.1f MB/s", x.Block, x.Parallel, x.MBs)
			if x.Latency != nil {
				line += fmt.Sprintf("   (cada lectura: %.1f ms, peor %.1f ms)", x.Latency.P50, x.Latency.Max)
			}
			if x.Errors > 0 && x.First != nil {
				line += "   ERROR: " + *x.First
			}
			fmt.Println(line)
		}
		fmt.Println()
	}
	print("Por la red, desde este PC:", r.Network)
	if r.Local != nil {
		if r.Local.Error != nil {
			fmt.Println("Disco de la consola: " + *r.Local.Error + "\n")
		} else {
			print("Desde el disco de la consola (para comparar):", r.Local.Runs)
		}
	}
	print("Dentro de la consola (127.0.0.1, el salto que añadiría ng):", r.Loopback.Runs)
}

func fail(format string, a ...any) {
	fmt.Fprintf(os.Stderr, "Error: "+format+"\n", a...)
	os.Exit(1)
}
