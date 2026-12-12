#include <metal_stdlib>
using namespace metal;

uint4 unpack(uint p) { return uint4(p & 255, (p >> 8) & 255, (p >> 16) & 255, p >> 24); }
uint pack(uint4 p) { return p.x | (p.y << 8) | (p.z << 16) | (p.w << 24); }

uint4 blend(uint4 under, uint4 color, uint aa, uint mode) {
    if (mode == 3) {
        uint weight = aa + 1;
        uint kept = 256 - ((color.w * weight) >> 8);
        return min(((color * weight) >> 8) + ((under * kept) >> 8), uint4(255));
    }
    if (color.w == 255 && aa == 255) return color;
    if (all(color == uint4(0, 0, 0, 255))) {
        uint4 result = (under * (256 - aa)) >> 8;
        result.w += aa;
        return result;
    }
    if (mode == 0) {
        uint4 source = aa == 255 ? color : (color * (aa + 1)) >> 8;
        return (source + ((under * (256 - source.w)) >> 8)) & 255;
    }
    if (mode == 1) {
        if (color.w == 255) {
            int weight = int(aa + (aa >> 7));
            return uint4(int4(under) + (((int4(color) - int4(under)) * weight) >> 8)) & 255;
        }
        uint weight = aa + 1;
        uint product = 0xffff - color.w * weight;
        uint kept = (product + (product >> 8)) >> 8;
        return ((color * weight + under * kept) >> 8) & 255;
    }
    if (color.w == 255) {
        return (((color * aa + color) >> 8) + ((under * (255 - aa) + under) >> 8)) & 255;
    }
    uint4 left = (color * aa + color) >> 8;
    return (left + ((under * (255 - left.w) + under) >> 8)) & 255;
}

kernel void web_pixels(device const uint *work [[buffer(0)]], device uint *output [[buffer(1)]], uint at [[thread_position_in_grid]]) {
    uint width = work[0], height = work[1];
    if (at >= width * height) return;
    uint x = at % width, y = at / width;
    uint tile = (y / work[3]) * work[2] + x / work[3];
    uint first = work[4 + tile * 2], count = work[5 + tile * 2];
    uint4 pixel = uint4(0);
    for (uint i = 0; i < count; ++i) {
        uint op = work[first + i];
        if (x >= work[op] && y >= work[op + 1] && x < work[op + 2] && y < work[op + 3]) {
            pixel = blend(pixel, unpack(work[op + 4]), work[op + 5], work[op + 6]);
        }
    }
    if (pixel.w > 0 && pixel.w < 255) pixel.xyz = min((pixel.xyz * 255 + pixel.w / 2) / pixel.w, uint3(255));
    output[at] = pack(pixel);
}
