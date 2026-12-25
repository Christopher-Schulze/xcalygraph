package main

import (
	"context"

	pb "example.com/web/genproto"
)

func payNow(ctx context.Context, cc pb.Conn) {
	pb.NewPayServiceClient(cc).Charge(ctx, &pb.Money{})
}
