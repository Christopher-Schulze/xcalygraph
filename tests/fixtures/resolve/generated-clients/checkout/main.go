package main

import (
	"context"

	pb "example.com/checkout/genproto"
)

func chargeCard(ctx context.Context, cc pb.Conn) {
	pb.NewPayServiceClient(cc).Charge(ctx, &pb.Money{})
}
