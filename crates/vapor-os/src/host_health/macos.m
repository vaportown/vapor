// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <IOKit/ps/IOPowerSources.h>
#import <IOKit/ps/IOPSKeys.h>
#import <SystemConfiguration/SystemConfiguration.h>
#import <mach/mach.h>
#import <net/if.h>
#import <net/route.h>
#import <sys/sysctl.h>

bool vapor_host_cpu(uint64_t ticks[8]) {
    host_cpu_load_info_data_t counters = {0};
    mach_msg_type_number_t count = HOST_CPU_LOAD_INFO_COUNT;
    mach_port_t host = mach_host_self();
    kern_return_t status = host_statistics(host, HOST_CPU_LOAD_INFO, (host_info_t)&counters, &count);
    mach_port_deallocate(mach_task_self(), host);
    if (status != KERN_SUCCESS || count != HOST_CPU_LOAD_INFO_COUNT) return false;
    ticks[0] = counters.cpu_ticks[CPU_STATE_USER];
    ticks[1] = counters.cpu_ticks[CPU_STATE_NICE];
    ticks[2] = counters.cpu_ticks[CPU_STATE_SYSTEM];
    ticks[3] = counters.cpu_ticks[CPU_STATE_IDLE];
    return true;
}

bool vapor_host_memory(uint64_t *total, uint64_t *freeBytes) {
    size_t len = sizeof(*total);
    if (sysctlbyname("hw.memsize", total, &len, NULL, 0) != 0 || len != sizeof(*total)) return false;
    vm_statistics64_data_t vm = {0};
    mach_msg_type_number_t count = HOST_VM_INFO64_COUNT;
    mach_port_t host = mach_host_self();
    vm_size_t page = 0;
    kern_return_t status = host_statistics64(host, HOST_VM_INFO64, (host_info64_t)&vm, &count);
    kern_return_t pageStatus = host_page_size(host, &page);
    mach_port_deallocate(mach_task_self(), host);
    if (status != KERN_SUCCESS || pageStatus != KERN_SUCCESS || !page || !*total) return false;
    *freeBytes = (uint64_t)vm.free_count * page;
    return *freeBytes <= *total;
}

// A counter pair belongs to the same primary interface for both snapshots; a
// route change or unsupported kernel result leaves the rate unavailable.
bool vapor_host_network(uint32_t *index, uint64_t *rx, uint64_t *tx) {
    @autoreleasepool {
        unsigned int selected = 0;
        for (NSString *key in @[@"State:/Network/Global/IPv4", @"State:/Network/Global/IPv6"]) {
            id state = CFBridgingRelease(SCDynamicStoreCopyValue(NULL, (__bridge CFStringRef)key));
            if (![state isKindOfClass:NSDictionary.class]) continue;
            id interface = state[@"PrimaryInterface"];
            if (![interface isKindOfClass:NSString.class]) continue;
            const char *name = [interface UTF8String];
            if (!name || strnlen(name, IF_NAMESIZE) >= IF_NAMESIZE) continue;
            selected = if_nametoindex(name);
            if (selected) break;
        }
        if (!selected) return false;
        int mib[] = { CTL_NET, PF_ROUTE, 0, 0, NET_RT_IFLIST2, (int)selected };
        size_t length = 0;
        if (sysctl(mib, 6, NULL, &length, NULL, 0) != 0 || !length || length > 65536) return false;
        NSMutableData *buffer = [NSMutableData dataWithLength:length];
        if (sysctl(mib, 6, buffer.mutableBytes, &length, NULL, 0) != 0 || length > buffer.length) return false;
        const uint8_t *bytes = buffer.bytes;
        size_t offset = 0;
        while (length - offset >= 4) {
            uint16_t size = 0;
            memcpy(&size, bytes + offset, sizeof(size));
            if (size < 4 || size > length - offset) return false;
            if (bytes[offset+2] == RTM_VERSION && bytes[offset+3] == RTM_IFINFO2 && size >= sizeof(struct if_msghdr2)) {
                struct if_msghdr2 data = {0};
                memcpy(&data, bytes + offset, sizeof(data));
                if (data.ifm_index == selected && (data.ifm_flags & IFF_UP) && !(data.ifm_flags & IFF_LOOPBACK)) {
                    *index = selected; *rx = data.ifm_data.ifi_ibytes; *tx = data.ifm_data.ifi_obytes;
                    return true;
                }
            }
            offset += size;
        }
        return false;
    }
}

// Only the providing source and an internal battery's typed public properties
// are projected. Power for peripherals, charger ratings and estimates are excluded.
void vapor_host_power(int64_t *external, int64_t *percent, int64_t *charging, int64_t *milliwatts) {
    @autoreleasepool {
        id info = CFBridgingRelease(IOPSCopyPowerSourcesInfo());
        if (!info) return;
        NSString *provider = (__bridge NSString *)IOPSGetProvidingPowerSourceType((__bridge CFTypeRef)info);
        if ([provider isEqualToString:@kIOPSACPowerValue]) *external = 1;
        else if ([provider isEqualToString:@kIOPSBatteryPowerValue]) *external = 0;
        NSArray *sources = CFBridgingRelease(IOPSCopyPowerSourcesList((__bridge CFTypeRef)info));
        if (sources.count > 32) return;
        NSDictionary *battery = nil;
        for (id source in sources) {
            NSDictionary *desc = (__bridge NSDictionary *)IOPSGetPowerSourceDescription((__bridge CFTypeRef)info, (__bridge CFTypeRef)source);
            if (![desc[@kIOPSTypeKey] isEqual:@kIOPSInternalBatteryType]) continue;
            if ([desc[@kIOPSIsPresentKey] isEqual:@NO]) continue;
            if (battery) return;
            battery = desc;
        }
        NSNumber *amount = battery[@kIOPSCurrentCapacityKey], *max = battery[@kIOPSMaxCapacityKey];
        if ([amount isKindOfClass:NSNumber.class] && [max isKindOfClass:NSNumber.class]
            && max.longLongValue > 0 && amount.longLongValue >= 0 && amount.longLongValue <= max.longLongValue)
            *percent = (int64_t)(((__uint128_t)amount.unsignedLongLongValue * 100) / max.unsignedLongLongValue);
        NSNumber *state = battery[@kIOPSIsChargingKey];
        if ([state isKindOfClass:NSNumber.class]) *charging = state.boolValue;
        NSNumber *voltage = battery[@kIOPSVoltageKey], *current = battery[@kIOPSCurrentKey];
        int64_t microwatts;
        if (*charging == 1 && [voltage isKindOfClass:NSNumber.class] && [current isKindOfClass:NSNumber.class]
            && voltage.longLongValue > 0 && current.longLongValue >= 0
            && !__builtin_mul_overflow(voltage.longLongValue, current.longLongValue, &microwatts))
            *milliwatts = microwatts / 1000;
    }
}

int vapor_host_thermal(void) {
    @autoreleasepool {
        switch (NSProcessInfo.processInfo.thermalState) {
            case NSProcessInfoThermalStateNominal: return 0;
            case NSProcessInfoThermalStateFair: return 1;
            case NSProcessInfoThermalStateSerious: return 2;
            case NSProcessInfoThermalStateCritical: return 3;
            default: return -1;
        }
    }
}

double vapor_host_input_idle(void) {
    CFDictionaryRef session = CGSessionCopyCurrentDictionary();
    if (!session) return -1;
    bool console = CFEqual(kCFBooleanTrue, CFDictionaryGetValue(session, kCGSessionOnConsoleKey) ?: kCFNull);
    bool loggedIn = CFEqual(kCFBooleanTrue, CFDictionaryGetValue(session, kCGSessionLoginDoneKey) ?: kCFNull);
    CFRelease(session);
    if (!console || !loggedIn) return -1;
    return CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType);
}
