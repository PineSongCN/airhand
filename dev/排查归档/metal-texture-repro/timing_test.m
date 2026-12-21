// 验证：fence waitUntilCompleted 是否真的等到之前所有 completed handler 执行完。
#import <Metal/Metal.h>
#import <Foundation/Foundation.h>
#include <stdio.h>
#include <mach/mach_time.h>
int main(void) {
    @autoreleasepool {
        id<MTLDevice> d = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> q = [d newCommandQueue];
        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatR8Unorm width:8 height:8 mipmapped:NO];
        td.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
        id<MTLTexture> a = [d newTextureWithDescriptor:td];
        id<MTLTexture> b = [d newTextureWithDescriptor:td];
        // 提交 5 个命令缓冲，每个 completed handler 睡 50ms
        for (int i = 0; i < 5; i++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLBlitCommandEncoder> e = [cb blitCommandEncoder];
            [e copyFromTexture:a sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0) sourceSize:MTLSizeMake(8,8,1) toTexture:b destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0,0,0)];
            [e endEncoding];
            [cb addCompletedHandler:^(id<MTLCommandBuffer> c){ usleep(50*1000); }];
            [cb commit];
        }
        uint64_t t0 = mach_absolute_time();
        id<MTLCommandBuffer> fence = [q commandBuffer];
        [fence commit];
        [fence waitUntilCompleted];
        uint64_t t1 = mach_absolute_time();
        static mach_timebase_info_data_t tb; mach_timebase_info(&tb);
        double ms = (double)(t1-t0) * (double)tb.numer / (double)tb.denom / 1e6;
        printf("fence wait took %.1f ms (5 handlers x 50ms = 250ms if it waits for all)\n", ms);
    }
    return 0;
}
