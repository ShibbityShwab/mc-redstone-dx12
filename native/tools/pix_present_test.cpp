// pix_present_test.cpp - minimal D3D12 swapchain fixture for the factory PIX sensor.
//
// PIX GPU captures are delimited by Present(), so an offscreen/no-swapchain
// process cannot be GPU-captured (measured 2026-12-12: E_PIX_DEVICE_TARGET_PROCESS_TERMINATED
// for every offscreen variant). This tiny app is the deterministic Present-capable
// target for the capture sensor: it creates a hidden 320x240 flip-model swapchain
// and presents a colour-ramp for N frames.
//
//   pix_present_test.exe [frames] [sleepMs]
//
// The window is intentionally never shown. Used only by
// native/tests/build-and-run-pix-capture.ps1 (factory shader tier sensor).
#include <windows.h>

#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <cstdio>
#include <cstdlib>

using Microsoft::WRL::ComPtr;

static LRESULT CALLBACK WndProc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_DESTROY) {
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(h, m, w, l);
}

int main(int argc, char** argv) {
    const UINT kW = 320, kH = 240;
    const int kFrames = (argc > 1) ? atoi(argv[1]) : 900;
    const int kSleepMs = (argc > 2) ? atoi(argv[2]) : 8;
    WNDCLASSEXW wc = {sizeof(wc)};
    wc.style = CS_HREDRAW | CS_VREDRAW;
    wc.lpfnWndProc = WndProc;
    wc.hInstance = GetModuleHandleW(nullptr);
    wc.lpszClassName = L"FactoryPixPresentTest";
    RegisterClassExW(&wc);
    HWND hwnd = CreateWindowExW(0, wc.lpszClassName, L"factory-pix-present-test",
        WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, kW, kH,
        nullptr, nullptr, wc.hInstance, nullptr);
    if (!hwnd) {
        std::printf("[pix-present] CreateWindow failed err=%lu\n", GetLastError());
        return 1;
    }

    ComPtr<IDXGIFactory4> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
        std::printf("[pix-present] factory failed\n");
        return 1;
    }
    ComPtr<IDXGIAdapter1> adapter;
    for (UINT i = 0; factory->EnumAdapters1(i, &adapter) == S_OK; ++i) {
        DXGI_ADAPTER_DESC1 d{};
        adapter->GetDesc1(&d);
        if (!(d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)) break;
        adapter.Reset();
    }
    if (!adapter) {
        std::printf("[pix-present] no hardware adapter\n");
        return 1;
    }

    ComPtr<ID3D12Device> device;
    const HRESULT devHr = D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&device));
    if (FAILED(devHr)) {
        std::printf("[pix-present] D3D12CreateDevice failed 0x%08lx\n", (unsigned long)devHr);
        return 1;
    }

    ComPtr<ID3D12CommandQueue> queue;
    D3D12_COMMAND_QUEUE_DESC qd{};
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (FAILED(device->CreateCommandQueue(&qd, IID_PPV_ARGS(&queue)))) {
        std::printf("[pix-present] queue failed\n");
        return 1;
    }

    ComPtr<IDXGISwapChain1> swapchain;
    DXGI_SWAP_CHAIN_DESC1 scd{};
    scd.Width = kW;
    scd.Height = kH;
    scd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    scd.SampleDesc.Count = 1;
    scd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    scd.BufferCount = 2;
    scd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    scd.AlphaMode = DXGI_ALPHA_MODE_IGNORE;
    if (FAILED(factory->CreateSwapChainForHwnd(queue.Get(), hwnd, &scd, nullptr, nullptr, &swapchain))) {
        std::printf("[pix-present] swapchain failed\n");
        return 1;
    }

    ComPtr<ID3D12DescriptorHeap> rtvHeap;
    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
    hd.NumDescriptors = 2;
    device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&rtvHeap));
    const UINT rtvSize = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    ComPtr<ID3D12Resource> backbuffers[2];
    for (UINT i = 0; i < 2; ++i) {
        swapchain->GetBuffer(i, IID_PPV_ARGS(&backbuffers[i]));
        D3D12_CPU_DESCRIPTOR_HANDLE h = rtvHeap->GetCPUDescriptorHandleForHeapStart();
        h.ptr += (SIZE_T)i * rtvSize;
        device->CreateRenderTargetView(backbuffers[i].Get(), nullptr, h);
    }

    ComPtr<ID3D12CommandAllocator> alloc;
    device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc));
    ComPtr<ID3D12GraphicsCommandList> list;
    device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(), nullptr,
        IID_PPV_ARGS(&list));
    list->Close();

    ComPtr<ID3D12Fence> fence;
    device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence));
    HANDLE ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    UINT64 fenceValue = 0;

    std::printf("[pix-present] device+swapchain up (%ux%u), pid=%lu; presenting\n",
        kW, kH, (unsigned long)GetCurrentProcessId());
    std::fflush(stdout);

    D3D12_RESOURCE_BARRIER barriers[2] = {};
    barriers[0].Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    barriers[0].Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    barriers[1] = barriers[0];

    HRESULT lastPresent = S_OK;
    for (int f = 0; f < kFrames; ++f) {
        const UINT bi = (UINT)(f % 2);
        alloc->Reset();
        list->Reset(alloc.Get(), nullptr);
        barriers[0].Transition.pResource = backbuffers[bi].Get();
        barriers[0].Transition.StateBefore = D3D12_RESOURCE_STATE_PRESENT;
        barriers[0].Transition.StateAfter = D3D12_RESOURCE_STATE_RENDER_TARGET;
        list->ResourceBarrier(1, &barriers[0]);
        D3D12_CPU_DESCRIPTOR_HANDLE h = rtvHeap->GetCPUDescriptorHandleForHeapStart();
        h.ptr += (SIZE_T)bi * rtvSize;
        const float c = (float)((f * 7) % 255) / 255.0f;
        const float color[4] = {c, 0.25f, 1.0f - c, 1.0f};
        list->ClearRenderTargetView(h, color, 0, nullptr);
        barriers[1].Transition.pResource = backbuffers[bi].Get();
        barriers[1].Transition.StateBefore = D3D12_RESOURCE_STATE_RENDER_TARGET;
        barriers[1].Transition.StateAfter = D3D12_RESOURCE_STATE_PRESENT;
        list->ResourceBarrier(1, &barriers[1]);
        list->Close();
        ID3D12CommandList* lists[] = {list.Get()};
        queue->ExecuteCommandLists(1, lists);
        lastPresent = swapchain->Present(0, 0);
        const UINT64 v = ++fenceValue;
        queue->Signal(fence.Get(), v);
        if (fence->GetCompletedValue() < v) {
            fence->SetEventOnCompletion(v, ev);
            WaitForSingleObject(ev, 5000);
        }
        if (f % 100 == 0) {
            std::printf("[pix-present] frame %d present=0x%08lx\n", f, (unsigned long)lastPresent);
            std::fflush(stdout);
        }
        Sleep(kSleepMs);
    }
    CloseHandle(ev);
    std::printf("[pix-present] done %d frames lastPresent=0x%08lx\n", kFrames,
        (unsigned long)lastPresent);
    std::fflush(stdout);
    Sleep(1000);
    return 0;
}
