// repro5b: 忠实复刻 app 时序——渲染线程提交若干帧后立即(同一线程)释放 cache，
// 此时最后提交的命令缓冲仍在途，其 completed handler 在 completion 线程释放 keep(纹理)，
// 与渲染线程的 cache teardown 并发 → 复现 bufferBackingNotInUse 竞态崩溃。
#import <Metal/Metal.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <stdio.h>
#include <stdlib.h>

static const char *kShader = R"MSL(
#include <metal_stdlib>
using namespace metal;
struct V { float4 p [[position]]; float2 uv; };
vertex V vs(uint id [[vertex_id]]) {
    float2 q = float2((id<<1)&2, id&2);
    return { float4(q.x*2-1, 1-q.y*2, 0, 1), q };
}
fragment float4 fs(V v [[stage_in]], texture2d<float> luma [[texture(0)]], texture2d<float> chroma [[texture(1)]]) {
    constexpr sampler s(coord::normalized, address::clamp_to_edge, filter::linear);
    return float4(luma.sample(s, v.uv).r, chroma.sample(s, v.uv).rg, 1.0);
}
)MSL";

static CVPixelBufferRef makeBuffer(int w, int h) {
    NSDictionary *attrs = @{
        (__bridge id)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (__bridge id)kCVPixelBufferMetalCompatibilityKey: @YES,
        (__bridge id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
    };
    CVPixelBufferRef pb = NULL;
    CVPixelBufferCreate(NULL, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                        (__bridge CFDictionaryRef)attrs, &pb);
    return pb;
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        int frames = argc > 1 ? atoi(argv[1]) : 2000;
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [device newCommandQueue];
        CVMetalTextureCacheRef cache = NULL;
        CVMetalTextureCacheCreate(NULL, NULL, device, NULL, &cache);

        id<MTLLibrary> lib = [device newLibraryWithSource:[NSString stringWithUTF8String:kShader]
                                                  options:nil error:nil];
        MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
        pd.vertexFunction = [lib newFunctionWithName:@"vs"];
        pd.fragmentFunction = [lib newFunctionWithName:@"fs"];
        pd.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
        id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:pd error:nil];

        const int w = 128, h = 128;
        MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
            width:w height:h mipmapped:NO];
        d.usage = MTLTextureUsageRenderTarget;
        id<MTLTexture> dst = [device newTextureWithDescriptor:d];

        for (int i = 0; i < frames; i++) {
            @autoreleasepool {
                CVPixelBufferRef pb = makeBuffer(w, h);
                CVMetalTextureRef y = NULL, uv = NULL;
                CVMetalTextureCacheCreateTextureFromImage(NULL, cache, pb, NULL, MTLPixelFormatR8Unorm, w, h, 0, &y);
                CVMetalTextureCacheCreateTextureFromImage(NULL, cache, pb, NULL, MTLPixelFormatRG8Unorm, w/2, h/2, 1, &uv);
                id<MTLCommandBuffer> cb = [queue commandBuffer];
                MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
                pass.colorAttachments[0].texture = dst;
                pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
                pass.colorAttachments[0].storeAction = MTLStoreActionStore;
                id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:pass];
                [enc setRenderPipelineState:pipeline];
                [enc setFragmentTexture:CVMetalTextureGetTexture(y) atIndex:0];
                [enc setFragmentTexture:CVMetalTextureGetTexture(uv) atIndex:1];
                [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
                [enc endEncoding];
                NSArray *keep = @[(__bridge id)pb, CFBridgingRelease(y), CFBridgingRelease(uv)];
                [cb addCompletedHandler:^(id<MTLCommandBuffer> b) { (void)keep; }];
                [cb commit];
                CVPixelBufferRelease(pb);
            }
        }

        // 模拟 ah_metal_close 的修复：先排空队列，再释放 cache。
        printf("DRAINING queue before releasing cache (FIXED)...\n");
        fflush(stdout);
        {
            id<MTLCommandBuffer> fence = [queue commandBuffer];
            [fence commit];
            [fence waitUntilCompleted];
        }
        CFRelease(cache);
        cache = NULL;

        // 给 completion 线程时间与 cache teardown 并发释放纹理
        [NSThread sleepForTimeInterval:0.5];
        printf("NO CRASH this run\n");
    }
    return 0;
}
