using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class NaruBootstrapResources
{
    private const int Icon = 3, GroupIcon = 14, VersionResource = 16;
    private const ushort EnglishUS = 0x0409, UnicodeCodePage = 1200;
    private delegate bool ResourceName(IntPtr module, IntPtr type, IntPtr name, IntPtr param);
    private delegate bool ResourceLanguage(IntPtr module, IntPtr type, IntPtr name, ushort language, IntPtr param);

    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true, CharSet = CharSet.Unicode)]
    private static extern IntPtr LoadLibraryExW(string path, IntPtr reserved, uint flags);
    [DllImport("kernel32.dll")]
    private static extern bool FreeLibrary(IntPtr module);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool EnumResourceNamesW(IntPtr module, IntPtr type, ResourceName callback, IntPtr param);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool EnumResourceLanguagesW(IntPtr module, IntPtr type, IntPtr name, ResourceLanguage callback, IntPtr param);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true, CharSet = CharSet.Unicode)]
    private static extern IntPtr BeginUpdateResourceW(string path, bool deleteExisting);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool UpdateResourceW(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, int length);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool EndUpdateResourceW(IntPtr update, bool discard);
    [DllImport("kernel32.dll", SetLastError = true, ExactSpelling = true, CharSet = CharSet.Unicode)]
    private static extern bool MoveFileExW(string source, string destination, uint flags);
    [DllImport("imagehlp.dll", SetLastError = true, ExactSpelling = true)]
    private static extern bool ImageEnumerateCertificates(SafeFileHandle file, ushort filter, out uint count, IntPtr indices, uint capacity);

    public static bool HasEmbeddedSignature(string path)
    {
        using (FileStream file = File.OpenRead(path))
        {
            uint count;
            Check(ImageEnumerateCertificates(file.SafeFileHandle, 0xFF, out count, IntPtr.Zero, 0), "ImageEnumerateCertificates");
            return count != 0;
        }
    }

    public static void Publish(string source, string destination)
    {
        // The temporary file lives beside the destination, so this is a same-volume rename.
        const uint ReplaceExisting = 1;
        Check(MoveFileExW(source, destination, ReplaceExisting), "MoveFileEx");
    }

    public static void Brand(string path, string iconPath, string version)
    {
        byte[] versionData = BuildVersion(version, FileVersionInfo.GetVersionInfo(path));
        byte[] ico = File.ReadAllBytes(iconPath);
        if (ico.Length < 22 || BitConverter.ToUInt16(ico, 0) != 0 || BitConverter.ToUInt16(ico, 2) != 1)
            throw new InvalidDataException("Invalid product ICO.");
        int count = BitConverter.ToUInt16(ico, 4);
        if (count == 0 || 6 + 16 * count > ico.Length)
            throw new InvalidDataException("Invalid product ICO directory.");

        var usedImageIds = new HashSet<int>();
        var groupIds = new List<int>();
        ushort[] versionLanguages;
        ushort[] groupLanguages;
        int groupId;
        const uint AsResource = 0x22; // LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE
        IntPtr module = LoadLibraryExW(path, IntPtr.Zero, AsResource);
        Check(module != IntPtr.Zero, "LoadLibraryEx");
        try
        {
            ReadIds(module, Icon, id => usedImageIds.Add(id));
            ReadIds(module, GroupIcon, id => groupIds.Add(id));
            // Replace the first group, which supplies the executable's shell icon.
            groupId = groupIds.Count == 0 ? 32512 : groupIds.Min();
            groupLanguages = ReadLanguages(module, GroupIcon, groupId);
            versionLanguages = ReadLanguages(module, VersionResource, 1);
        }
        finally { FreeLibrary(module); }

        IntPtr update = BeginUpdateResourceW(path, false);
        Check(update != IntPtr.Zero, "BeginUpdateResource");
        try
        {
            byte[] group;
            using (var writer = new BinaryWriter(new MemoryStream()))
            {
                writer.Write(ico, 0, 6);
                int imageId = 0;
                for (int i = 0; i < count; i++)
                {
                    int entry = 6 + 16 * i;
                    int size = BitConverter.ToInt32(ico, entry + 8);
                    int offset = BitConverter.ToInt32(ico, entry + 12);
                    if (size <= 0 || offset < 6 + 16 * count || offset > ico.Length - size)
                        throw new InvalidDataException("Invalid product ICO image.");
                    while (++imageId <= ushort.MaxValue && usedImageIds.Contains(imageId)) { }
                    if (imageId > ushort.MaxValue)
                        throw new InvalidDataException("No free icon resource identifier.");
                    var image = new byte[size];
                    Array.Copy(ico, offset, image, 0, size);
                    writer.Write(ico, entry, 12);
                    writer.Write((ushort)imageId); // The resource group stores an ID in place of the file offset.
                    Put(update, Icon, imageId, groupLanguages, image);
                }
                group = ((MemoryStream)writer.BaseStream).ToArray();
            }
            Put(update, GroupIcon, groupId, groupLanguages, group);
            Put(update, VersionResource, 1, versionLanguages, versionData);
        }
        catch
        {
            EndUpdateResourceW(update, true);
            throw;
        }
        Check(EndUpdateResourceW(update, false), "EndUpdateResource");
    }

    private static void ReadIds(IntPtr module, int type, Action<int> add)
    {
        if (!EnumResourceNamesW(module, (IntPtr)type, (m, t, name, p) =>
        {
            long id = name.ToInt64();
            if (id > 0 && id <= ushort.MaxValue) add((int)id);
            return true;
        }, IntPtr.Zero) && Marshal.GetLastWin32Error() != 1813) // ERROR_RESOURCE_TYPE_NOT_FOUND
            Check(false, "EnumResourceNames");
    }

    private static ushort[] ReadLanguages(IntPtr module, int type, int id)
    {
        var languages = new List<ushort>();
        if (!EnumResourceLanguagesW(module, (IntPtr)type, (IntPtr)id, (m, t, n, language, p) =>
        {
            languages.Add(language);
            return true;
        }, IntPtr.Zero))
        {
            int error = Marshal.GetLastWin32Error();
            if (error != 1813 && error != 1814) // ERROR_RESOURCE_TYPE_NOT_FOUND, ERROR_RESOURCE_NAME_NOT_FOUND
                throw new Win32Exception(error, "EnumResourceLanguages");
        }
        return languages.Count == 0 ? new[] { EnglishUS } : languages.ToArray();
    }

    private static void Put(IntPtr update, int type, int id, ushort[] languages, byte[] data)
    {
        foreach (ushort language in languages)
            Check(UpdateResourceW(update, (IntPtr)type, (IntPtr)id, language, data, data.Length), "UpdateResource");
    }

    private static byte[] BuildVersion(string displayVersion, FileVersionInfo original)
    {
        string[] sections = displayVersion.Split(new[] { '-' }, 2);
        string[] numbers = sections[0].Split('.');
        uint major = ushort.Parse(numbers[0], CultureInfo.InvariantCulture);
        uint minor = ushort.Parse(numbers[1], CultureInfo.InvariantCulture);
        uint patch = ushort.Parse(numbers[2], CultureInfo.InvariantCulture);
        uint high = (major << 16) | minor;
        uint low = patch << 16;
        // MSI uses fixed FILEVERSION for replacement. The bootstrap code still has its CEF version.
        uint fileHigh = ((uint)original.FileMajorPart << 16) | (uint)original.FileMinorPart;
        uint fileLow = ((uint)original.FileBuildPart << 16) | (uint)original.FilePrivatePart;
        uint flags = sections.Length == 2 ? 2u : 0u; // VS_FF_PRERELEASE
        // VS_FIXEDFILEINFO, VOS_NT_WINDOWS32, VFT_APP.
        var fixedInfo = new uint[] { 0xFEEF04BD, 0x00010000, fileHigh, fileLow, high, low, 0x3F, flags, 0x00040004, 1, 0, 0, 0 };
        var binary = new byte[fixedInfo.Length * sizeof(uint)];
        Buffer.BlockCopy(fixedInfo, 0, binary, 0, binary.Length);
        const string Name = "\uB098\uB8E8 \uBE0C\uB77C\uC6B0\uC800"; // Korean product name, independent of the script encoding.
        var strings = VersionBlock("040904B0", true, null,
            TextBlock("CompanyName", "Naru"),
            TextBlock("FileDescription", Name),
            TextBlock("FileVersion", original.FileVersion ?? "0.0.0.0"),
            TextBlock("InternalName", "naru-cef"),
            TextBlock("OriginalFilename", "naru-cef.exe"),
            TextBlock("ProductName", Name),
            TextBlock("ProductVersion", displayVersion));
        byte[] language = { (byte)(EnglishUS & 0xFF), EnglishUS >> 8, (byte)(UnicodeCodePage & 0xFF), UnicodeCodePage >> 8 };
        return VersionBlock("VS_VERSION_INFO", false, binary,
            VersionBlock("StringFileInfo", true, null, strings),
            VersionBlock("VarFileInfo", true, null, VersionBlock("Translation", false, language)));
    }

    private static byte[] TextBlock(string key, string text)
    {
        return VersionBlock(key, true, Encoding.Unicode.GetBytes(text + "\0"));
    }

    // VERSIONINFO blocks align their values and children to DWORD boundaries.
    private static byte[] VersionBlock(string key, bool text, byte[] value, params byte[][] children)
    {
        using (var stream = new MemoryStream())
        using (var writer = new BinaryWriter(stream))
        {
            writer.Write((ushort)0);
            writer.Write((ushort)(value == null ? 0 : value.Length / (text ? 2 : 1)));
            writer.Write((ushort)(text ? 1 : 0));
            writer.Write(Encoding.Unicode.GetBytes(key + "\0"));
            if (value != null)
            {
                Pad(writer);
                writer.Write(value);
            }
            foreach (byte[] child in children)
            {
                Pad(writer);
                writer.Write(child);
            }
            writer.Seek(0, SeekOrigin.Begin);
            writer.Write(checked((ushort)stream.Length));
            return stream.ToArray();
        }
    }

    private static void Pad(BinaryWriter writer)
    {
        while ((writer.BaseStream.Position & 3) != 0) writer.Write((byte)0);
    }

    private static void Check(bool success, string operation)
    {
        if (!success) throw new Win32Exception(Marshal.GetLastWin32Error(), operation);
    }
}
