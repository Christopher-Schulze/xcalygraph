// Package embedtypes covers struct and interface embedding shapes.
package embedtypes

import (
	io "io"

	"example.com/app/internal/printer"
)

// Box is a generic container.
type Box[T any] struct {
	value T
}

// Base is the bare embedded type.
type Base struct {
	Name string
}

// Bare embeds one local type.
type Bare struct {
	Base
}

// Qualified embeds a type of another package.
type Qualified struct {
	printer.Buffer
}

// PointerBare embeds a pointer to a local type.
type PointerBare struct {
	*Base
}

// PointerQualified embeds a pointer to a foreign type.
type PointerQualified struct {
	*printer.Buffer
}

// GenericBare embeds an instantiated local generic.
type GenericBare struct {
	Box[int]
}

// GenericQualified embeds an instantiated foreign generic.
type GenericQualified struct {
	printer.Box[string]
}

// PointerGenericBare embeds a pointer to an instantiated local generic.
type PointerGenericBare struct {
	*Box[int]
}

// PointerGenericQualified embeds a pointer to an instantiated foreign generic.
type PointerGenericQualified struct {
	*printer.Box[string]
}

// Named keeps named fields of the same types: none of these is an embedding.
type Named struct {
	base    Base
	buf     printer.Buffer
	ptr     *Base
	box     Box[int]
	foreign *printer.Buffer
}

// Closer is a local interface.
type Closer interface {
	Close() error
}

// IfaceBare embeds a local interface.
type IfaceBare interface {
	Closer
}

// IfaceQualified embeds a foreign interface.
type IfaceQualified interface {
	io.Reader
	Close() error
}

// IfaceGeneric embeds an instantiated generic type element.
type IfaceGeneric interface {
	Box[int]
}
