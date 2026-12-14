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

uint4 lay(uint4 under, uint4 src, uint opacity) {
    if (opacity == 0 || src.w == 0) return under;
    if (opacity == 255) {
        uint4 n = under * (255 - src.w) + 128;
        return min(src + ((n + (n >> 8)) >> 8), uint4(255));
    }
    uint weight = opacity + 1;
    uint product = 0xffff - src.w * weight;
    uint kept = (product + (product >> 8)) >> 8;
    return min((src * weight + under * kept) >> 8, uint4(255));
}

uint4 filtered(device const uint *data, device const uint *arena, uint x, uint y) {
    device const uint *u = data + 6 + 3 * (x + data[2]);
    device const uint *v = data + 6 + 3 * (data[1] + y + data[3]);
    device const uint *image = arena + data[5];
    device const uint *a = image + v[0] * data[0];
    device const uint *b = image + v[1] * data[0];
    return ((unpack(a[u[0]]) * (16 - u[2]) + unpack(a[u[1]]) * u[2]) * (16 - v[2]) +
            (unpack(b[u[0]]) * (16 - u[2]) + unpack(b[u[1]]) * u[2]) * v[2]) >> 8;
}

uint4 convolve(device const uint *data, uint x, uint y, uint width, uint height) {
    uint count = data[0], radius = count / 2;
    uint4 sum = uint4(data[1]);
    bool vertical = data[3] != 0;
    uint coord = vertical ? y : x;
    uint extent = vertical ? height : width;
    device const uint *image = data + 4 + count;
    for (uint i = 0; i < count; ++i) {
        uint pos = coord + i - radius;
        if (pos < extent) {
            uint at = vertical ? pos * width + x : y * width + pos;
            sum += unpack(image[at]) * data[4 + i];
        }
    }
    return min(mulhi(sum, uint4(data[2])), uint4(255));
}

kernel void web_pixels(device const uint *work [[buffer(0)]], device uint *output [[buffer(1)]], device const uint *arena [[buffer(2)]], uint at [[thread_position_in_grid]]) {
    uint width = work[0], height = work[1];
    if (at >= width * height) return;
    uint x = at % width, y = at / width;
    uint tile = (y / work[3]) * work[2] + x / work[3];
    uint first = work[6 + tile * 2], count = work[7 + tile * 2];
    uint stack[16], depth = 0;
    uint4 pixel = uint4(0);
    for (uint i = 0; i < count; ++i) {
        uint op = work[first + i];
        if (x >= work[op] && y >= work[op + 1] && x < work[op + 2] && y < work[op + 3]) {
            uint mode = work[op + 6], alpha = work[op + 5], value = work[op + 4];
            if (mode < 4) {
                pixel = blend(pixel, unpack(value), alpha, mode);
            } else if (mode == 4) {
                stack[depth++] = pack(pixel);
                pixel = uint4(0);
            } else if (mode == 5) {
                pixel = lay(unpack(stack[--depth]), pixel, alpha);
            } else {
                device const uint *data = work + work[4] + value;
                if (mode == 10) { pixel = convolve(data, x, y, width, height); continue; }
                uint dx = x - work[op], dy = y - work[op + 1];
                uint4 src = mode == 8 ? filtered(data, arena, dx, dy) : unpack(data[dy * (work[op+2] - work[op]) + dx]);
                if (mode == 6) pixel = min(src + ((pixel * (256 - src.w)) >> 8), uint4(255));
                else if (mode == 11) pixel = src;
                else pixel = lay(pixel, src, alpha);
            }
        }
    }
    if (!work[5] && pixel.w > 0 && pixel.w < 255) pixel.xyz = min((pixel.xyz * 255 + pixel.w / 2) / pixel.w, uint3(255));
    output[at] = pack(pixel);
}
