#import <UIKit/UIKit.h>

// A Bluetooth restoration can launch the process without creating a scene.
// Exact's Swift providers are created on demand by the first scene.
extern void vana_launch(void);

@interface VanaLaunch : NSObject
@end

@implementation VanaLaunch
+ (void)load {
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(launch:)
        name:UIApplicationDidFinishLaunchingNotification object:nil];
}
+ (void)launch:(NSNotification *)notification {
    vana_launch();
}
@end
