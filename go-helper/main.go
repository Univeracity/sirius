package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"runtime"
)

const (
	helperName      = "sirius-go-helper"
	helperVersion   = "0.4.0"
	protocolVersion = "sirius.code.v1"
)

type Request struct {
	Op           string   `json:"op"`
	Root         string   `json:"root,omitempty"`
	Scope        string   `json:"scope,omitempty"`
	IncludeTests bool     `json:"include_tests,omitempty"`
	ExtraFiles   []string `json:"extra_files,omitempty"`
	ScanVendor   bool     `json:"scan_vendor,omitempty"`
	TargetFile   string   `json:"target_file,omitempty"`
	TargetLine   int      `json:"target_line,omitempty"`
	TargetName   string   `json:"target_name,omitempty"`
	Strict       bool     `json:"strict,omitempty"`
}

type HandshakeResponse struct {
	OK        bool     `json:"ok"`
	Helper    string   `json:"helper"`
	Version   string   `json:"version"`
	Protocol  string   `json:"protocol"`
	GoVersion string   `json:"go_version"`
	Ops       []string `json:"ops"`
}

type ErrorResponse struct {
	OK      bool   `json:"ok"`
	Code    string `json:"code"`
	Message string `json:"message"`
}

func handleRequest(req Request) any {
	switch req.Op {
	case "handshake":
		return HandshakeResponse{
			OK:        true,
			Helper:    helperName,
			Version:   helperVersion,
			Protocol:  protocolVersion,
			GoVersion: runtime.Version(),
			Ops:       []string{"handshake", "sigs", "trust", "impact", "holes", "profile"},
		}
	case "sigs":
		if req.Root == "" {
			return ErrorResponse{
				OK:      false,
				Code:    "missing_root",
				Message: "sigs request requires a non-empty root path",
			}
		}
		resp, err := collectGoSigs(req.Root, req.Scope, req.IncludeTests)
		if err != nil {
			return ErrorResponse{
				OK:      false,
				Code:    "sigs_error",
				Message: err.Error(),
			}
		}
		return resp
	case "trust":
		if req.Root == "" {
			return ErrorResponse{
				OK:      false,
				Code:    "missing_root",
				Message: "trust request requires a non-empty root path",
			}
		}
		resp, err := collectGoTrustWithOptions(req.Root, req.Scope, req.IncludeTests, req.ExtraFiles, req.ScanVendor)
		if err != nil {
			return ErrorResponse{
				OK:      false,
				Code:    "trust_error",
				Message: err.Error(),
			}
		}
		return resp
	case "impact":
		if req.Root == "" || req.TargetFile == "" || req.TargetName == "" {
			return ErrorResponse{
				OK:      false,
				Code:    "missing_target",
				Message: "impact request requires root, target_file, and target_name",
			}
		}
		resp, err := collectGoImpact(req.Root, req.TargetFile, req.TargetLine, req.TargetName, req.Strict)
		if err != nil {
			return ErrorResponse{
				OK:      false,
				Code:    "impact_error",
				Message: err.Error(),
			}
		}
		return resp
	case "holes":
		if req.Root == "" {
			return ErrorResponse{
				OK:      false,
				Code:    "missing_root",
				Message: "holes request requires a non-empty root path",
			}
		}
		resp, err := collectGoHoles(req.Root, req.Scope, req.IncludeTests)
		if err != nil {
			return ErrorResponse{
				OK:      false,
				Code:    "holes_error",
				Message: err.Error(),
			}
		}
		return resp
	case "profile":
		if req.Root == "" {
			return ErrorResponse{
				OK:      false,
				Code:    "missing_root",
				Message: "profile request requires a non-empty root path",
			}
		}
		resp, err := collectGoProfile(req.Root)
		if err != nil {
			return ErrorResponse{
				OK:      false,
				Code:    "profile_error",
				Message: err.Error(),
			}
		}
		return resp
	default:
		return ErrorResponse{
			OK:      false,
			Code:    "unsupported_op",
			Message: fmt.Sprintf("unsupported operation: %q", req.Op),
		}
	}
}

const maxASTWarnings = 50

func appendBoundedWarning(warnings *[]string, suppressed *int, msg string) {
	if len(*warnings) < maxASTWarnings {
		*warnings = append(*warnings, msg)
	} else {
		*suppressed++
	}
}

func finalizeBoundedWarnings(warnings []string, suppressed int) []string {
	if suppressed > 0 {
		warnings = append(warnings, fmt.Sprintf("...and %d additional read/parse/traversal warning(s) omitted", suppressed))
	}
	return warnings
}

func serveLines(r io.Reader, w io.Writer) error {
	scanner := bufio.NewScanner(r)
	enc := json.NewEncoder(w)
	for scanner.Scan() {
		line := scanner.Bytes()
		if len(line) == 0 {
			continue
		}
		var req Request
		if err := json.Unmarshal(line, &req); err != nil {
			if encErr := enc.Encode(ErrorResponse{
				OK:      false,
				Code:    "invalid_json",
				Message: err.Error(),
			}); encErr != nil {
				return encErr
			}
			continue
		}
		if err := enc.Encode(handleRequest(req)); err != nil {
			return err
		}
	}
	return scanner.Err()
}

func main() {
	showVersion := flag.Bool("version", false, "print companion helper version and exit")
	flag.Parse()

	if *showVersion {
		fmt.Printf("%s %s (%s, %s)\n", helperName, helperVersion, protocolVersion, runtime.Version())
		return
	}

	if err := serveLines(os.Stdin, os.Stdout); err != nil {
		if encErr := json.NewEncoder(os.Stderr).Encode(ErrorResponse{
			OK:      false,
			Code:    "io_error",
			Message: err.Error(),
		}); encErr != nil {
			fmt.Fprintf(os.Stderr, "{\"ok\":false,\"code\":\"io_error\",\"message\":%q}\n", err.Error())
		}
		os.Exit(1)
	}
}
