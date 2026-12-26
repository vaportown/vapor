// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// [queue.first] Read Rex's current session ID, never terminal text or input events.
// Rex.sdef calls these properties "current session", "remote", and "id".
#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>

typedef NSAppleEventDescriptor AE;

static AE *property(AE *object, OSType code) {
    AE *record = [AE recordDescriptor];
    [record setDescriptor:[AE descriptorWithTypeCode:typeProperty] forKeyword:keyAEDesiredClass];
    [record setDescriptor:object forKeyword:keyAEContainer];
    [record setDescriptor:[AE descriptorWithEnumCode:formPropertyID] forKeyword:keyAEKeyForm];
    [record setDescriptor:[AE descriptorWithTypeCode:code] forKeyword:keyAEKeyData];
    return [record coerceToDescriptorType:typeObjectSpecifier];
}

static AE *get(AE *target, OSType code) {
    AE *event = [AE appleEventWithEventClass:kAECoreSuite eventID:kAEGetData
        targetDescriptor:target returnID:kAutoGenerateReturnID transactionID:kAnyTransactionID];
    AE *session = property([AE nullDescriptor], 'RxCS');
    [event setParamDescriptor:property(session,code) forKeyword:keyDirectObject];
    AE *reply = [event sendEventWithOptions:NSAppleEventSendWaitForReply |
        NSAppleEventSendNeverInteract | NSAppleEventSendDontRecord timeout:0.2 error:nil];
    return [reply paramDescriptorForKeyword:keyDirectObject];
}

static BOOL idle(double seconds) {
    double age = CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState,
                                                        kCGAnyInputEventType);
    return isfinite(age) && age >= seconds;
}

int vapor_idle_rex(const char *group, double seconds) {
    @autoreleasepool {
        NSWorkspace *workspace = NSWorkspace.sharedWorkspace;
        NSRunningApplication *front = workspace.frontmostApplication;
        if (![front.bundleIdentifier isEqualToString:@"com.superlogical.rex"] || !idle(seconds)) return 0;
        if (group == NULL) return front.processIdentifier;
        AE *target = [AE descriptorWithProcessIdentifier:front.processIdentifier];
        // A permission prompt would itself interrupt the person.
        if (AEDeterminePermissionToAutomateTarget(target.aeDesc, kAECoreSuite, kAEGetData, false) != noErr) return 0;
        AE *remote = [get(target, 'RxRm') coerceToDescriptorType:typeBoolean];
        if (!remote || remote.booleanValue) return 0;
        NSString *current = get(target, 'ID  ').stringValue;
        NSString *expected = [NSString stringWithUTF8String:group];
        if (![current isEqualToString:expected] &&
            ![current hasSuffix:[@"/" stringByAppendingString:expected]]) return 0;
        if (workspace.frontmostApplication.processIdentifier != front.processIdentifier || !idle(seconds)) return 0;
        return front.processIdentifier;
    }
}
