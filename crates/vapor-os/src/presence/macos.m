// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
//
// Adapted from vaportown/presence (commit c04010476b9828655ef2486a81a72693bec801ea),
// Sources/PresenceSystem/SystemProbe.swift, Devices.swift and Processes.swift.
// MIT License, Copyright (c) 2026 Hraness. The full notice is in presence.rs.
//
// Every reading here comes from an API that needs no privacy permission: none asks for
// the microphone, the camera, Input Monitoring, or Accessibility. A result of -1 means
// the reading failed and the caller reports it unknown.

#import <Foundation/Foundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMediaIO/CMIOHardware.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <dlfcn.h>
#import <libproc.h>
#import <sys/proc_info.h>
#import <sys/sysctl.h>

// 1 with a GUI (Aqua) session, 0 without one (over ssh, or no login at the console).
int vapor_presence_session(int *locked, int *on_console) {
    @autoreleasepool {
        NSDictionary *session = CFBridgingRelease(CGSessionCopyCurrentDictionary());
        if (![session isKindOfClass:NSDictionary.class]) return 0;
        id isLocked = session[@"CGSSessionScreenIsLocked"];
        *locked = [isLocked respondsToSelector:@selector(boolValue)] ? [isLocked boolValue] : 0;
        id console = session[(__bridge NSString *)kCGSessionOnConsoleKey];
        *on_console = [console respondsToSelector:@selector(boolValue)] ? [console boolValue] : -1;
        return 1;
    }
}

// Seconds since the last key press (modifiers included) and since any input. The HID
// system state counts hardware input only and needs no Input Monitoring grant.
bool vapor_presence_idle(double *key, double *input) {
    CGEventSourceStateID source = kCGEventSourceStateHIDSystemState;
    double down = CGEventSourceSecondsSinceLastEventType(source, kCGEventKeyDown);
    double flags = CGEventSourceSecondsSinceLastEventType(source, kCGEventFlagsChanged);
    *key = down < flags ? down : flags;
    *input = CGEventSourceSecondsSinceLastEventType(source, kCGAnyInputEventType);
    return *key >= 0 && *input >= 0;
}

bool vapor_presence_displays(uint32_t *online, uint32_t *awake) {
    CGDirectDisplayID ids[32];
    uint32_t count = 0;
    if (CGGetOnlineDisplayList(32, ids, &count) != kCGErrorSuccess) return false;
    uint32_t on = 0;
    for (uint32_t i = 0; i < count; i++) {
        if (!CGDisplayIsAsleep(ids[i])) on++;
    }
    *online = count;
    *awake = on;
    return true;
}

// Whether a process with this short name (`p_comm`) runs: one sysctl over the table.
int vapor_presence_process_running(const char *name) {
    int mib[3] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    size_t length = 0;
    if (sysctl(mib, 3, NULL, &length, NULL, 0) != 0) return -1;
    // The table can grow between the two calls.
    length += 64 * sizeof(struct kinfo_proc);
    struct kinfo_proc *table = malloc(length);
    if (!table) return -1;
    if (sysctl(mib, 3, table, &length, NULL, 0) != 0) {
        free(table);
        return -1;
    }
    int found = 0;
    for (size_t i = 0; i < length / sizeof(struct kinfo_proc); i++) {
        if (strncmp(table[i].kp_proc.p_comm, name, MAXCOMLEN) == 0) {
            found = 1;
            break;
        }
    }
    free(table);
    return found;
}

// libsystem's `responsibility_get_pid_responsible_for_pid`, looked up at run time
// because no SDK header declares it. WebKit's media and content processes are launchd
// children whose responsible process is the app that owns the web view.
static pid_t responsible_pid(pid_t pid) {
    static pid_t (*lookup)(pid_t);
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        lookup = (pid_t (*)(pid_t))dlsym(RTLD_DEFAULT, "responsibility_get_pid_responsible_for_pid");
    });
    if (!lookup) return -1;
    pid_t found = lookup(pid);
    return found > 0 ? found : -1;
}

// Name, parent, and responsible process of a process; false when it is gone.
bool vapor_presence_process(int32_t pid, char name[64], int32_t *ppid, int32_t *responsible) {
    if (pid <= 0) return false;
    struct proc_bsdinfo info;
    if (proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != (int)sizeof(info)) return false;
    const char *source = info.pbi_name[0] ? info.pbi_name : info.pbi_comm;
    strlcpy(name, source, 64);
    *ppid = (int32_t)info.pbi_ppid;
    *responsible = responsible_pid(pid);
    return true;
}

struct vapor_presence_assertion {
    int32_t pid;
    int32_t on_behalf_of;
    char process[64];
    char name[128];
};

static bool keeps_display_on(id type) {
    return [type isKindOfClass:NSString.class]
        && ([type isEqualToString:@"PreventUserIdleDisplaySleep"]
            || [type isEqualToString:@"NoDisplaySleepAssertion"]);
}

// User-space power assertions that keep the display on, by owning process, as
// `pmset -g assertions` lists them. Returns how many there are, or -1.
long vapor_presence_display_assertions(struct vapor_presence_assertion *out, size_t cap) {
    @autoreleasepool {
        CFDictionaryRef raw = NULL;
        if (IOPMCopyAssertionsByProcess(&raw) != kIOReturnSuccess || !raw) return -1;
        NSDictionary *byPid = CFBridgingRelease(raw);
        if (![byPid isKindOfClass:NSDictionary.class]) return -1;
        long count = 0;
        for (NSNumber *pid in byPid) {
            NSArray *list = byPid[pid];
            if (![list isKindOfClass:NSArray.class]) continue;
            for (NSDictionary *entry in list) {
                if (![entry isKindOfClass:NSDictionary.class]) continue;
                if (!keeps_display_on(entry[@"AssertType"]) && !keeps_display_on(entry[@"AssertionTrueType"])) continue;
                if ((size_t)count < cap) {
                    struct vapor_presence_assertion *slot = &out[count];
                    id owner = entry[@"AssertPID"];
                    slot->pid = [owner isKindOfClass:NSNumber.class] ? [owner intValue] : ([pid isKindOfClass:NSNumber.class] ? [pid intValue] : -1);
                    id behalf = entry[@"AssertionOnBehalfOfPID"];
                    slot->on_behalf_of = [behalf isKindOfClass:NSNumber.class] ? [behalf intValue] : -1;
                    id name = entry[@"Process Name"];
                    const char *text = [name isKindOfClass:NSString.class] ? [name UTF8String] : NULL;
                    strlcpy(slot->process, text ? text : "", sizeof(slot->process));
                    id label = entry[@"AssertName"];
                    const char *labelText = [label isKindOfClass:NSString.class] ? [label UTF8String] : NULL;
                    strlcpy(slot->name, labelText ? labelText : "", sizeof(slot->name));
                }
                count++;
            }
        }
        return count;
    }
}

static AudioObjectPropertyAddress global(AudioObjectPropertySelector selector) {
    AudioObjectPropertyAddress address = {selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    return address;
}

// Whether a process other than `own`, or one it is responsible for, records from a
// microphone. Reads each CoreAudio client's `kAudioProcessPropertyIsRunningInput`, which
// ignores devices that only play sound. -1 when the process list is unreadable.
static int process_recording_input(pid_t own) {
    AudioObjectPropertyAddress address = global(kAudioHardwarePropertyProcessObjectList);
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &address, 0, NULL, &size) != noErr) return -1;
    UInt32 count = size / sizeof(AudioObjectID);
    if (count == 0) return 0;
    AudioObjectID *processes = calloc(count, sizeof(AudioObjectID));
    if (!processes) return -1;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &address, 0, NULL, &size, processes) != noErr) {
        free(processes);
        return -1;
    }
    int found = 0;
    int unreadable = 0;
    for (UInt32 i = 0; i < size / sizeof(AudioObjectID); i++) {
        AudioObjectPropertyAddress input = global(kAudioProcessPropertyIsRunningInput);
        UInt32 running = 0;
        UInt32 runningSize = sizeof(running);
        if (AudioObjectGetPropertyData(processes[i], &input, 0, NULL, &runningSize, &running) != noErr) {
            // A process that will not answer may be recording. Let the device check decide.
            unreadable = 1;
            continue;
        }
        if (!running) continue;
        AudioObjectPropertyAddress pidAddress = global(kAudioProcessPropertyPID);
        pid_t pid = 0;
        UInt32 pidSize = sizeof(pid);
        if (AudioObjectGetPropertyData(processes[i], &pidAddress, 0, NULL, &pidSize, &pid) == noErr && pid > 0
            && (pid == own || responsible_pid(pid) == own)) continue;
        found = 1;
        break;
    }
    free(processes);
    return found || !unreadable ? found : -1;
}

// Whether any audio input device is open in any process. Says a device is open, not
// what it hears. -1 when CoreAudio fails.
static int any_input_device_running(void) {
    AudioObjectPropertyAddress address = global(kAudioHardwarePropertyDevices);
    UInt32 size = 0;
    if (AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &address, 0, NULL, &size) != noErr) return -1;
    UInt32 count = size / sizeof(AudioObjectID);
    if (count == 0) return 0;
    AudioObjectID *devices = calloc(count, sizeof(AudioObjectID));
    if (!devices) return -1;
    if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &address, 0, NULL, &size, devices) != noErr) {
        free(devices);
        return -1;
    }
    int found = 0;
    for (UInt32 i = 0; i < size / sizeof(AudioObjectID); i++) {
        AudioObjectPropertyAddress streams = {kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput, kAudioObjectPropertyElementMain};
        UInt32 streamBytes = 0;
        if (AudioObjectGetPropertyDataSize(devices[i], &streams, 0, NULL, &streamBytes) != noErr || streamBytes == 0) continue;
        AudioObjectPropertyAddress running = global(kAudioDevicePropertyDeviceIsRunningSomewhere);
        UInt32 value = 0;
        UInt32 valueSize = sizeof(value);
        if (AudioObjectGetPropertyData(devices[i], &running, 0, NULL, &valueSize, &value) == noErr && value) {
            found = 1;
            break;
        }
    }
    free(devices);
    return found;
}

int vapor_presence_microphone(int32_t own) {
    int perProcess = process_recording_input(own);
    return perProcess >= 0 ? perProcess : any_input_device_running();
}

// Whether any camera runs in any process. Needs no camera permission.
int vapor_presence_camera(void) {
    CMIOObjectPropertyAddress address = {kCMIOHardwarePropertyDevices, kCMIOObjectPropertyScopeGlobal, kCMIOObjectPropertyElementMain};
    UInt32 size = 0;
    if (CMIOObjectGetPropertyDataSize(kCMIOObjectSystemObject, &address, 0, NULL, &size) != 0) return -1;
    UInt32 count = size / sizeof(CMIOObjectID);
    if (count == 0) return 0;
    CMIOObjectID *devices = calloc(count, sizeof(CMIOObjectID));
    if (!devices) return -1;
    UInt32 used = 0;
    if (CMIOObjectGetPropertyData(kCMIOObjectSystemObject, &address, 0, NULL, size, &used, devices) != 0) {
        free(devices);
        return -1;
    }
    int found = 0;
    for (UInt32 i = 0; i < used / sizeof(CMIOObjectID); i++) {
        CMIOObjectPropertyAddress running = {kCMIODevicePropertyDeviceIsRunningSomewhere, kCMIOObjectPropertyScopeGlobal, kCMIOObjectPropertyElementMain};
        UInt32 value = 0;
        UInt32 valueUsed = 0;
        if (CMIOObjectGetPropertyData(devices[i], &running, 0, NULL, sizeof(value), &valueUsed, &value) == 0 && value) {
            found = 1;
            break;
        }
    }
    free(devices);
    return found;
}
