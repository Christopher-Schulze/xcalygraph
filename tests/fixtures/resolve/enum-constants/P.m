#import "P.h"

@implementation P
- (void)run:(PinMode)mode {
    switch (mode) {
        case PinModeNone:
            break;
        case PinModeKey: {
            [self stop];
        }
    }
    self.mode = PinModeKey;
    if (mode != PinModeNone) { return; }
}
- (void)stop {}
@end
