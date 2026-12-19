#import <Foundation/Foundation.h>
#include <unistd.h>
#include <errno.h>
#include <stdio.h>
#include <sys/stat.h>

static NSURL *target_url(const unsigned char *path, size_t length) {
    NSString *name = [[NSString alloc] initWithBytes:path length:length
                                          encoding:NSUTF8StringEncoding];
    return name ? [NSURL fileURLWithPath:name] : nil;
}

static int failure(NSError *error, unsigned char *buffer, size_t capacity) {
    snprintf((char *)buffer, capacity, "%s",
             error ? error.localizedDescription.UTF8String : "Invalid filesystem path");
    return -1;
}

int iv_can_trash(const unsigned char *path, size_t length,
                 unsigned char *buffer, size_t capacity) {
    @autoreleasepool {
        NSURL *url = target_url(path, length);
        if (!url) return failure(nil, buffer, capacity);
        NSError *error = nil;
        NSURL *volume = nil;
        if (![url getResourceValue:&volume forKey:NSURLVolumeURLKey error:&error])
            return failure(error, buffer, capacity);
        if ([volume.path isEqualToString:url.path]) {
            snprintf((char *)buffer, capacity, "Volume roots cannot be deleted");
            return -1;
        }
        NSURL *trash = [[NSFileManager defaultManager]
            URLForDirectory:NSTrashDirectory inDomain:NSUserDomainMask
            appropriateForURL:url create:YES error:&error];
        if (!trash) {
            // A known unsupported location can use permanent deletion. Other
            // failures (offline drives, permissions, etc.) must not authorize it.
            if ([error.domain isEqualToString:NSCocoaErrorDomain] &&
                (error.code == NSFeatureUnsupportedError ||
                 error.code == NSFileWriteUnsupportedSchemeError ||
                 error.code == NSFileNoSuchFileError)) return 0;
            return failure(error, buffer, capacity);
        }
        struct stat source_info, trash_info;
        if (stat(url.URLByDeletingLastPathComponent.fileSystemRepresentation, &source_info) != 0 ||
            stat(trash.fileSystemRepresentation, &trash_info) != 0)
            return failure([NSError errorWithDomain:NSPOSIXErrorDomain
                                               code:errno userInfo:nil], buffer, capacity);
        if (source_info.st_dev != trash_info.st_dev) return 0;
        if (access(trash.fileSystemRepresentation, W_OK | X_OK) != 0)
            return failure([NSError errorWithDomain:NSPOSIXErrorDomain
                                               code:errno userInfo:nil], buffer, capacity);
        return 1;
    }
}

int iv_trash(const unsigned char *path, size_t length,
             unsigned char *buffer, size_t capacity) {
    @autoreleasepool {
        NSURL *url = target_url(path, length);
        if (!url) return failure(nil, buffer, capacity);
        NSError *error = nil;
        if (![[NSFileManager defaultManager] trashItemAtURL:url
                                        resultingItemURL:nil error:&error])
            return failure(error, buffer, capacity);
        return 1;
    }
}
