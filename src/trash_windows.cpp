#include <windows.h>
#include <shellapi.h>
#include <shlobj.h>
#include <shobjidl.h>
#include <string>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <initializer_list>

static std::wstring target_path(const unsigned char *bytes, size_t length) {
    std::wstring path(length / sizeof(wchar_t), L'\0');
    memcpy(path.data(), bytes, length);
    return path;
}

static int failure(HRESULT hr, unsigned char *buffer, size_t capacity) {
    snprintf(reinterpret_cast<char *>(buffer), capacity,
             "Recycle Bin operation failed (0x%08lx)", static_cast<unsigned long>(hr));
    return -1;
}

static HRESULT shell_path(const std::wstring &original, std::wstring &result) {
    result = original;
    if (original.rfind(L"\\\\?\\UNC\\", 0) == 0)
        result = L"\\\\" + original.substr(8);
    else if (original.rfind(L"\\\\?\\", 0) == 0)
        result = original.substr(4);

    // The Shell expects ordinary paths. Verify that removing the extended
    // prefix cannot redirect deletion (for example, by trimming a final dot).
    BY_HANDLE_FILE_INFORMATION identities[2] = {};
    const std::wstring *paths[] = {&original, &result};
    for (size_t i = 0; i < 2; ++i) {
        HANDLE file = CreateFileW(paths[i]->c_str(), FILE_READ_ATTRIBUTES,
                                  FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                                  nullptr, OPEN_EXISTING,
                                  FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                                  nullptr);
        if (file == INVALID_HANDLE_VALUE) return HRESULT_FROM_WIN32(GetLastError());
        BOOL success = GetFileInformationByHandle(file, &identities[i]);
        DWORD error = success ? ERROR_SUCCESS : GetLastError();
        CloseHandle(file);
        if (!success) return HRESULT_FROM_WIN32(error);
    }
    if (identities[0].dwVolumeSerialNumber != identities[1].dwVolumeSerialNumber ||
        identities[0].nFileIndexHigh != identities[1].nFileIndexHigh ||
        identities[0].nFileIndexLow != identities[1].nFileIndexLow)
        return HRESULT_FROM_WIN32(ERROR_INVALID_NAME);
    return S_OK;
}

extern "C" int iv_can_trash(const unsigned char *bytes, size_t length,
                           unsigned char *buffer, size_t capacity) {
    auto path = target_path(bytes, length);
    wchar_t root[MAX_PATH];
    if (!GetVolumePathNameW(path.c_str(), root, MAX_PATH))
        return failure(HRESULT_FROM_WIN32(GetLastError()), buffer, capacity);
    auto normalized = path;
    while (!normalized.empty() && (normalized.back() == L'\\' || normalized.back() == L'/'))
        normalized.pop_back();
    std::wstring volume(root);
    while (!volume.empty() && (volume.back() == L'\\' || volume.back() == L'/'))
        volume.pop_back();
    if (_wcsicmp(normalized.c_str(), volume.c_str()) == 0)
        return failure(E_ACCESSDENIED, buffer, capacity);
    UINT type = GetDriveTypeW(root);
    if (type == DRIVE_REMOTE || type == DRIVE_CDROM) return 0;
    if (type != DRIVE_FIXED && type != DRIVE_REMOVABLE)
        return failure(E_FAIL, buffer, capacity);
    wchar_t volume_name[MAX_PATH];
    if (!GetVolumeNameForVolumeMountPointW(root, volume_name, MAX_PATH))
        return failure(HRESULT_FROM_WIN32(GetLastError()), buffer, capacity);
    const wchar_t *guid = wcschr(volume_name, L'{');
    const wchar_t *end = guid ? wcschr(guid, L'}') : nullptr;
    if (!end) return failure(E_FAIL, buffer, capacity);
    std::wstring settings = L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket";
    std::wstring volume_settings = settings + L"\\Volume\\" + std::wstring(guid, end + 1);
    for (const auto &key : {settings, volume_settings}) {
        DWORD disabled = 0, size = sizeof(disabled);
        LSTATUS status = RegGetValueW(HKEY_CURRENT_USER, key.c_str(), L"NukeOnDelete",
                                      RRF_RT_REG_DWORD, nullptr, &disabled, &size);
        if (status == ERROR_SUCCESS && disabled != 0) return 0;
        if (status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND)
            return failure(HRESULT_FROM_WIN32(status), buffer, capacity);
    }
    SHQUERYRBINFO info = {};
    info.cbSize = sizeof(info);
    HRESULT hr = SHQueryRecycleBinW(root, &info);
    if (FAILED(hr)) return failure(hr, buffer, capacity);
    return 1;
}

extern "C" int iv_trash(const unsigned char *bytes, size_t length,
                       unsigned char *buffer, size_t capacity) {
    std::wstring path;
    HRESULT hr = shell_path(target_path(bytes, length), path);
    if (FAILED(hr)) return failure(hr, buffer, capacity);
    HRESULT initialized = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    if (FAILED(initialized)) return failure(initialized, buffer, capacity);
    IShellItem *item = nullptr, *parent = nullptr, *bin = nullptr, *recycled = nullptr;
    ITransferSource *source = nullptr;
    hr = SHCreateItemFromParsingName(path.c_str(), nullptr, IID_PPV_ARGS(&item));
    if (SUCCEEDED(hr)) hr = item->GetParent(&parent);
    if (SUCCEEDED(hr)) hr = parent->BindToHandler(nullptr, BHID_Transfer, IID_PPV_ARGS(&source));
    if (SUCCEEDED(hr)) hr = SHGetKnownFolderItem(FOLDERID_RecycleBinFolder,
                                                KF_FLAG_DEFAULT, nullptr, IID_PPV_ARGS(&bin));
    // Unlike IFileOperation::DeleteItem, RecycleItem cannot silently nuke an
    // item when recycling fails (size limits, settings, disconnected drives).
    if (SUCCEEDED(hr)) hr = source->RecycleItem(item, bin, TSF_NORMAL, &recycled);
    if (SUCCEEDED(hr) && !recycled) hr = E_FAIL;
    if (recycled) recycled->Release();
    if (bin) bin->Release();
    if (source) source->Release();
    if (parent) parent->Release();
    if (item) item->Release();
    CoUninitialize();
    return SUCCEEDED(hr) ? 1 : failure(hr, buffer, capacity);
}
