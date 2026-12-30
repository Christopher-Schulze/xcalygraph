package rows

import "sync/atomic"

type Row struct{}

func (r *Row) Render() string { return "" }

type Cell struct{}

func (c Cell) Render() string { return "" }

type Box[T any] struct{ Value T }

func (b Box[T]) Get() T { return b.Value }

func NewBox[T any]() *Box[T] { return nil }

type List[T any] []T

func (l List[T]) First() T { return l[0] }

type Rows = List[Row]

type Store[K comparable, V any] interface {
	Get(key K) V
	All() []V
}

type Pair[A, B any] struct {
	Left  A
	Right Box[B]
}

type Service struct {
	cache   Box[*Row]
	store   Store[int, Cell]
	current atomic.Pointer[Row]
}

func (s *Service) Cached() { s.cache.Value.Render() }

func (s *Service) Stored() { s.store.Get(1).Render() }

func (s *Service) Each() {
	for _, cell := range s.store.All() {
		cell.Render()
	}
}

func (s *Service) Current() {
	if row := s.current.Load(); row != nil {
		row.Render()
	}
}

func Made() { NewBox[*Row]().Get().Render() }

func Kept() {
	box := NewBox[Cell]()
	box.Value.Render()
}

func Named(rows Rows) {
	for _, row := range rows {
		row.Render()
	}
}

func First(cells List[Cell]) { cells.First().Render() }

func Second(pair Pair[Row, Cell]) { pair.Right.Value.Render() }

func Keyed(makers map[string]func() *Row, key string) { makers[key]().Render() }

// Nothing says what these hold.
func Number(box Box[int]) { box.Value.Render() }

func Open[T any](box Box[T]) { box.Value.Render() }

type Around struct{ Box[*Row] }

func Embedded(around Around) { around.Value.Render() }
