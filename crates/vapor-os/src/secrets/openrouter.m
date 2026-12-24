// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#import <Foundation/Foundation.h>
#import <LocalAuthentication/LocalAuthentication.h>
#import <Security/Security.h>

// Use one local generic password. The CLI never enumerates the keychain,
// requests other items, or sends a secret to the security command.
static NSMutableDictionary *item(void) {
    return [@{
        (__bridge id)kSecClass: (__bridge id)kSecClassGenericPassword,
        (__bridge id)kSecAttrService: @"town.vapor.cli.openrouter",
        (__bridge id)kSecAttrAccount: @"OpenRouter"
    } mutableCopy];
}

int vapor_openrouter_copy(uint8_t *output, size_t capacity, int background) {
    @autoreleasepool {
        NSMutableDictionary *query = item();
        if (background) {
            LAContext *context = [LAContext new];
            context.interactionNotAllowed = YES;
            query[(__bridge id)kSecUseAuthenticationContext] = context;
        }
        query[(__bridge id)kSecReturnData] = @YES;
        query[(__bridge id)kSecMatchLimit] = (__bridge id)kSecMatchLimitOne;
        CFTypeRef result = NULL;
        OSStatus status = SecItemCopyMatching((__bridge CFDictionaryRef)query, &result);
        if (status == errSecItemNotFound) return 0;
        if (status != errSecSuccess) return -1;
        NSData *bytes = CFBridgingRelease(result);
        if (![bytes isKindOfClass:[NSData class]] || !bytes.length || bytes.length > capacity) return -1;
        [bytes getBytes:output length:bytes.length];
        return (int)bytes.length;
    }
}

int vapor_openrouter_write(const uint8_t *bytes, size_t length) {
    @autoreleasepool {
        NSMutableDictionary *query = item();
        NSData *value = [NSData dataWithBytesNoCopy:(void *)bytes length:length freeWhenDone:NO];
        NSDictionary *changes = @{ (__bridge id)kSecValueData: value };
        OSStatus status = SecItemUpdate((__bridge CFDictionaryRef)query, (__bridge CFDictionaryRef)changes);
        if (status == errSecItemNotFound) {
            [query addEntriesFromDictionary:changes];
            query[(__bridge id)kSecAttrLabel] = @"Vapor for OpenRouter";
            status = SecItemAdd((__bridge CFDictionaryRef)query, NULL);
        }
        return status == errSecSuccess;
    }
}

int vapor_openrouter_forget(void) {
    @autoreleasepool {
        OSStatus status = SecItemDelete((__bridge CFDictionaryRef)item());
        return status == errSecSuccess || status == errSecItemNotFound;
    }
}
