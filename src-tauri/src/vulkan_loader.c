#include <windows.h>
#include <delayimp.h>
#include <string.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>

static INIT_ONCE loader_once = INIT_ONCE_STATIC_INIT;
static HMODULE loader;
static PFN_vkGetInstanceProcAddr instance_proc;

static BOOL CALLBACK resolve_loader(PINIT_ONCE once, PVOID parameter, PVOID *context) {
    (void)once;
    (void)parameter;
    (void)context;
    loader = LoadLibraryExW(L"vulkan-1.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (loader != NULL) {
        instance_proc = (PFN_vkGetInstanceProcAddr)GetProcAddress(loader, "vkGetInstanceProcAddr");
    }
    return TRUE;
}

static VKAPI_ATTR VkResult VKAPI_CALL unavailable_version(uint32_t *version) {
    (void)version;
    return VK_ERROR_INCOMPATIBLE_DRIVER;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL unavailable_instance_proc(VkInstance instance, const char *name) {
    (void)instance;
    // ggml probes Vulkan even in CPU mode and calls this Vulkan 1.1 entry point
    // unconditionally. Return an error it can handle instead of raising a Windows exception.
    if (strcmp(name, "vkEnumerateInstanceVersion") == 0) {
        return (PFN_vkVoidFunction)unavailable_version;
    }
    return NULL;
}

static FARPROC WINAPI resolve_vulkan_import(unsigned notification, PDelayLoadInfo info) {
    if (notification != dliStartProcessing || _stricmp(info->szDll, "vulkan-1.dll") != 0 ||
        !info->dlp.fImportByName) {
        return NULL;
    }
    InitOnceExecuteOnce(&loader_once, resolve_loader, NULL, NULL);
    if (strcmp(info->dlp.szProcName, "vkGetInstanceProcAddr") == 0 &&
        (instance_proc == NULL || instance_proc(NULL, "vkEnumerateInstanceVersion") == NULL)) {
        return (FARPROC)unavailable_instance_proc;
    }
    return loader == NULL ? NULL : GetProcAddress(loader, info->dlp.szProcName);
}

const PfnDliHook __pfnDliNotifyHook2 = resolve_vulkan_import;
