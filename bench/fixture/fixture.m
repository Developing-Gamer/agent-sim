// The app bench/snapshot measures on, and bench/screens looks at: screens that are the same on every machine and in
// every iOS, one per launch, named by FIXTURE_SCREEN:
//
//   table       a UITableView of 1000 rows, about a dozen of them on screen
//   long        1000 labels in a scroll view, all of them there at once, scrolled to the middle
//   form        labels, text fields, switches, a slider, a segmented control and buttons
//   ticks       a label that counts ("Tick 0007"), one step every FIXTURE_TICK_MS (default 1000)
//   still       the same label, never changing, next to a spinner that never stops
//   web         a web view with the page FIXTURE_URL
//   alert, sheet, safari, picker, permission
//               the table, and over it an alert, a sheet with the form, Safari's page FIXTURE_URL and the photo picker
//               (both drawn by processes of their own), and SpringBoard's question about notifications
//
// With FIXTURE_LOG=<file>, `ticks` appends a line "<n> <unix time in ms>" as the label changes, so a reader's delay can
// be told from the time of the change.
//
// Built by hooks/build.sh (there is no iOS SDK in the command line tools, so the UIKit it uses is declared here) and
// checked in as prebuilt/fixture; bench/snapshot makes the .app around it.
#import <Foundation/Foundation.h>
#include <dlfcn.h>
#include <time.h>

@interface UIColor : NSObject
+ (UIColor *)systemBackgroundColor;
@end
@interface UIResponder : NSObject
@end
@interface UIView : UIResponder
- (instancetype)initWithFrame:(CGRect)frame;
- (void)addSubview:(UIView *)view;
@property(nonatomic) CGRect frame;
@property(nonatomic, readonly) CGRect bounds;
@property(nonatomic, copy) UIColor *backgroundColor;
@end
@interface UIWindow : UIView
@property(nonatomic, strong) id rootViewController;
- (void)makeKeyAndVisible;
@end
@interface UIScreen : NSObject
+ (UIScreen *)mainScreen;
@property(nonatomic, readonly) CGRect bounds;
@end
@interface UILabel : UIView
@property(nonatomic, copy) NSString *text;
@end
@interface UITextField : UIView
@property(nonatomic, copy) NSString *placeholder;
@property(nonatomic) NSInteger borderStyle;
@end
@interface UISwitch : UIView
@property(nonatomic, getter=isOn) BOOL on;
@end
@interface UISlider : UIView
@property(nonatomic) float value;
@end
@interface UISegmentedControl : UIView
- (instancetype)initWithItems:(NSArray *)items;
@property(nonatomic) NSInteger selectedSegmentIndex;
@end
@interface UIActivityIndicatorView : UIView
- (void)startAnimating;
@end
@interface UIButton : UIView
+ (instancetype)buttonWithType:(NSInteger)type;
- (void)setTitle:(NSString *)title forState:(NSUInteger)state;
@end
@interface UINavigationItem : NSObject
@property(nonatomic, copy) NSString *title;
@end
@interface UIViewController : UIResponder
@property(nonatomic, strong) UIView *view;
@property(nonatomic, readonly) UINavigationItem *navigationItem;
- (void)viewDidAppear:(BOOL)animated;
- (void)presentViewController:(UIViewController *)shown animated:(BOOL)animated completion:(void (^)(void))done;
@end
@interface UIAlertAction : NSObject
+ (UIAlertAction *)actionWithTitle:(NSString *)title style:(NSInteger)style handler:(void (^)(UIAlertAction *))done;
@end
@interface UIAlertController : UIViewController
+ (UIAlertController *)alertControllerWithTitle:(NSString *)title message:(NSString *)message preferredStyle:(NSInteger)style;
- (void)addAction:(UIAlertAction *)action;
@end
@interface UIScrollView : UIView
@property(nonatomic) CGSize contentSize;
@property(nonatomic) CGPoint contentOffset;
@end
@interface UINavigationController : UIViewController
- (instancetype)initWithRootViewController:(UIViewController *)root;
@end
@interface UITableViewCell : UIView
- (instancetype)initWithStyle:(NSInteger)style reuseIdentifier:(NSString *)identifier;
@property(nonatomic, readonly) UILabel *textLabel, *detailTextLabel;
@end
@interface UITableView : UIView
- (UITableViewCell *)dequeueReusableCellWithIdentifier:(NSString *)identifier;
@end
@interface UITableViewController : UIViewController
@end
@interface NSIndexPath (UIKit)
@property(nonatomic, readonly) NSInteger row;
@end
// Of frameworks loaded only by the screens that show them
@interface WKWebView : UIView
- (id)loadRequest:(NSURLRequest *)request;
@end
@interface SFSafariViewController : UIViewController
- (instancetype)initWithURL:(NSURL *)url;
@end
@interface PHPickerViewController : UIViewController
- (instancetype)initWithConfiguration:(id)configuration;
@end
@interface UNUserNotificationCenter : NSObject
+ (UNUserNotificationCenter *)currentNotificationCenter;
- (void)requestAuthorizationWithOptions:(NSUInteger)options completionHandler:(void (^)(BOOL, NSError *))done;
@end
int UIApplicationMain(int argc, char *argv[], NSString *principal, NSString *delegate);

static NSString *setting(NSString *name, NSString *fallback) {
	return NSProcessInfo.processInfo.environment[name] ?: fallback;
}
static Class from(NSString *framework, NSString *name) {
	dlopen([NSString stringWithFormat:@"/System/Library/Frameworks/%@.framework/%@", framework, framework].UTF8String, RTLD_NOW);
	return NSClassFromString(name);
}

@interface FormScreen : UIViewController
@end

@interface TableScreen : UITableViewController
@property(nonatomic) BOOL shown;
@end
@implementation TableScreen
- (void)viewDidAppear:(BOOL)animated {
	[super viewDidAppear:animated];
	NSString *name = setting(@"FIXTURE_SCREEN", @"");
	if (self.shown) return;
	self.shown = YES;
	UIViewController *over = nil;
	if ([name isEqual:@"alert"]) {
		UIAlertController *alert = [UIAlertController alertControllerWithTitle:@"Delete the row?"
			message:@"This cannot be undone." preferredStyle:1];
		for (NSString *title in @[ @"Cancel", @"Delete" ])
			[alert addAction:[UIAlertAction actionWithTitle:title style:[title isEqual:@"Cancel"] ? 1 : 2 handler:nil]];
		over = alert;
	} else if ([name isEqual:@"sheet"]) {
		over = [FormScreen new];
	} else if ([name isEqual:@"safari"]) {
		over = [[from(@"SafariServices", @"SFSafariViewController") alloc] initWithURL:[NSURL URLWithString:setting(@"FIXTURE_URL", @"http://127.0.0.1/")]];
	} else if ([name isEqual:@"picker"]) {
		over = [[from(@"PhotosUI", @"PHPickerViewController") alloc] initWithConfiguration:[NSClassFromString(@"PHPickerConfiguration") new]];
	} else if ([name isEqual:@"permission"]) {
		[[from(@"UserNotifications", @"UNUserNotificationCenter") currentNotificationCenter]
			requestAuthorizationWithOptions:7 completionHandler:^(BOOL granted, NSError *error) {}];
	}
	if (over) [self presentViewController:over animated:NO completion:nil];
}
- (NSInteger)tableView:(UITableView *)table numberOfRowsInSection:(NSInteger)section {
	return 1000;
}
- (UITableViewCell *)tableView:(UITableView *)table cellForRowAtIndexPath:(NSIndexPath *)path {
	UITableViewCell *cell = [table dequeueReusableCellWithIdentifier:@"row"]
		?: [[UITableViewCell alloc] initWithStyle:3 reuseIdentifier:@"row"];  // title over subtitle
	cell.textLabel.text = [NSString stringWithFormat:@"Row %04ld", (long)path.row + 1];
	cell.detailTextLabel.text = [NSString stringWithFormat:@"Detail of row %ld", (long)path.row + 1];
	return cell;
}
@end

@interface LongScreen : UIViewController
@end
@implementation LongScreen
- (void)viewDidLoad {
	self.view.backgroundColor = UIColor.systemBackgroundColor;
	UIScrollView *scroll = [[UIScrollView alloc] initWithFrame:self.view.bounds];
	for (int i = 0; i < 1000; i++) {
		UILabel *label = [[UILabel alloc] initWithFrame:CGRectMake(20, 44 * i, 360, 44)];
		label.text = [NSString stringWithFormat:@"Line %04d", i + 1];
		[scroll addSubview:label];
	}
	scroll.contentSize = CGSizeMake(self.view.bounds.size.width, 44000);
	scroll.contentOffset = CGPointMake(0, 22000);
	[self.view addSubview:scroll];
}
@end

@interface WebScreen : UIViewController
@end
@implementation WebScreen
- (void)viewDidLoad {
	self.view.backgroundColor = UIColor.systemBackgroundColor;
	CGRect all = self.view.bounds;
	UIView *web = [[from(@"WebKit", @"WKWebView") alloc] initWithFrame:CGRectMake(0, 120, all.size.width, all.size.height - 200)];
	[(WKWebView *)web loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:setting(@"FIXTURE_URL", @"http://127.0.0.1/")]]];
	[self.view addSubview:web];
}
@end

@implementation FormScreen
- (void)viewDidLoad {
	self.view.backgroundColor = UIColor.systemBackgroundColor;
	double y = 110;
	for (NSString *name in @[ @"First name", @"Last name", @"Email", @"Street", @"City" ]) {
		UILabel *label = [[UILabel alloc] initWithFrame:CGRectMake(20, y, 110, 34)];
		label.text = name;
		UITextField *field = [[UITextField alloc] initWithFrame:CGRectMake(140, y, 240, 34)];
		field.placeholder = name;
		field.borderStyle = 3;
		[self.view addSubview:label];
		[self.view addSubview:field];
		y += 48;
	}
	for (NSString *name in @[ @"Newsletter", @"Gift wrap", @"Remember me" ]) {
		UILabel *label = [[UILabel alloc] initWithFrame:CGRectMake(20, y, 200, 34)];
		label.text = name;
		UISwitch *toggle = [[UISwitch alloc] initWithFrame:CGRectMake(310, y, 60, 34)];
		toggle.on = [name isEqual:@"Remember me"];
		[self.view addSubview:label];
		[self.view addSubview:toggle];
		y += 48;
	}
	UISlider *slider = [[UISlider alloc] initWithFrame:CGRectMake(20, y, 360, 34)];
	slider.value = 0.4;
	[self.view addSubview:slider];
	UISegmentedControl *size = [[UISegmentedControl alloc] initWithItems:@[ @"Small", @"Medium", @"Large" ]];
	size.frame = CGRectMake(20, y + 48, 360, 34);
	size.selectedSegmentIndex = 1;
	[self.view addSubview:size];
	y += 110;
	for (NSString *name in @[ @"Save", @"Cancel" ]) {
		UIButton *button = [UIButton buttonWithType:1];
		[button setTitle:name forState:0];
		button.frame = CGRectMake([name isEqual:@"Save"] ? 20 : 210, y, 170, 44);
		[self.view addSubview:button];
	}
}
@end

@interface TickScreen : UIViewController
@property(nonatomic, strong) UILabel *label;
@property(nonatomic) int count;
@property(nonatomic) FILE *log;
@end
@implementation TickScreen
- (void)viewDidLoad {
	self.view.backgroundColor = UIColor.systemBackgroundColor;
	self.label = [[UILabel alloc] initWithFrame:CGRectMake(20, 200, 360, 40)];
	self.label.text = @"Tick 0000";
	[self.view addSubview:self.label];
	if ([setting(@"FIXTURE_SCREEN", @"") isEqual:@"still"]) {
		UIActivityIndicatorView *spinner = [[UIActivityIndicatorView alloc] initWithFrame:CGRectMake(180, 300, 40, 40)];
		[self.view addSubview:spinner];
		[spinner startAnimating];
		return;
	}
	NSString *log = setting(@"FIXTURE_LOG", nil);
	if (log) self.log = fopen(log.fileSystemRepresentation, "a");
	[NSTimer scheduledTimerWithTimeInterval:setting(@"FIXTURE_TICK_MS", @"1000").doubleValue / 1000
	                                 target:self selector:@selector(tick) userInfo:nil repeats:YES];
}
- (void)tick {
	self.label.text = [NSString stringWithFormat:@"Tick %04d", ++self.count];
	struct timespec now;
	clock_gettime(CLOCK_REALTIME, &now);
	if (self.log) {
		fprintf(self.log, "%d %.3f\n", self.count, now.tv_sec * 1e3 + now.tv_nsec / 1e6);
		fflush(self.log);
	}
}
@end

@interface FixtureDelegate : UIResponder
@property(nonatomic, strong) UIWindow *window;
@end
@implementation FixtureDelegate
- (BOOL)application:(id)app didFinishLaunchingWithOptions:(NSDictionary *)options {
	NSString *name = setting(@"FIXTURE_SCREEN", @"table");
	NSDictionary *screens = @{ @"form": FormScreen.class, @"long": LongScreen.class, @"web": WebScreen.class,
		@"ticks": TickScreen.class, @"still": TickScreen.class };
	UIViewController *screen = [(screens[name] ?: TableScreen.class) new];
	screen.navigationItem.title = [@"Fixture " stringByAppendingString:name];
	self.window = [[UIWindow alloc] initWithFrame:UIScreen.mainScreen.bounds];
	self.window.rootViewController = [[UINavigationController alloc] initWithRootViewController:screen];
	[self.window makeKeyAndVisible];
	return YES;
}
@end

int main(int argc, char *argv[]) {
	@autoreleasepool {
		return UIApplicationMain(argc, argv, nil, NSStringFromClass(FixtureDelegate.class));
	}
}
