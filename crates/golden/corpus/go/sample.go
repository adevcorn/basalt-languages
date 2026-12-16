// Package inventory tracks a small set of items and their counts.
package inventory

import (
	"fmt"
	"os"
	"sort"
	"testing"
)

// Item is a single counted entry in the inventory.
type Item struct {
	Name  string
	Count int
}

// Store groups items and reports totals.
type Store struct {
	items map[string]int
	keys  []string
}

// Reporter describes anything that can render a summary.
type Reporter interface {
	Summarize() string
}

// NewStore returns an empty store.
func NewStore() *Store {
	return &Store{items: make(map[string]int)}
}

// Add increases the count for name by n and returns the new total.
func (s *Store) Add(name string, n int) int {
	s.items[name] += n
	s.keys = append(s.keys, name)
	return s.items[name]
}

// Summarize implements Reporter for Store.
func (s *Store) Summarize() string {
	sort.Strings(s.keys)
	var total int
	for _, k := range s.keys {
		total += s.items[k]
	}
	return fmt.Sprintf("%d items", total)
}

// Print writes each entry to the given writer.
func (s *Store) Print(w *os.File) {
	for i, k := range s.keys {
		if i > 0 {
			fmt.Fprintln(w)
		}
		fmt.Fprintf(w, "%s: %d", k, s.items[k])
	}
}

// Run drives the sample program.
func Run() int {
	store := NewStore()
	store.Add("apples", 3)
	store.Add("pears", 2)

	go func() { _ = store.Summarize() }()
	defer store.Print(os.Stdout)

	if store.Add("apples", 1) <= 0 {
		return 1
	}
	switch {
	case len(store.keys) > 0:
		fmt.Println(store.Summarize())
	default:
		return 2
	}
	return 0
}

func TestRun(t *testing.T) {
	if got := Run(); got != 0 {
		t.Fatalf("Run() = %d", got)
	}
}
