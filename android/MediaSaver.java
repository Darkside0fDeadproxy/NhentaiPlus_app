package com.nhentaiplus.app;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.media.MediaScannerConnection;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;

public class MediaSaver {

    private static String cleanSub(String subFolder) {
        if (subFolder == null) return "";
        String s = subFolder.trim().replaceAll("[<>:\"/\\\\|?*\\x00-\\x1F]", "_").replaceAll("\\s+", " ").trim();
        return s.equals("_") ? "" : s;
    }

    public static String saveFileToDownloads(
            Context ctx,
            String srcPath,
            String fileName,
            String mimeType,
            String subFolder
    ) {
        File srcFile = new File(srcPath);
        try {
            if (!srcFile.exists()) return "ERR:Source file missing";
            String mime = (mimeType == null || mimeType.isEmpty()) ? "application/zip" : mimeType;
            String sub = cleanSub(subFolder);

            if (Build.VERSION.SDK_INT >= 29) {
                String relDir = Environment.DIRECTORY_DOWNLOADS + "/nHentaiPlus" + (sub.isEmpty() ? "" : "/" + sub);
                String relQuery = relDir + "/";
                Uri collection = MediaStore.Downloads.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);

                // Replace old entry with same filename if re-downloaded
                try (Cursor c = ctx.getContentResolver().query(
                        collection,
                        new String[]{ MediaStore.MediaColumns._ID },
                        MediaStore.MediaColumns.DISPLAY_NAME + "=? AND " + MediaStore.MediaColumns.RELATIVE_PATH + "=?",
                        new String[]{ fileName, relQuery },
                        null
                )) {
                    if (c != null && c.moveToFirst()) {
                        long id = c.getLong(0);
                        ctx.getContentResolver().delete(Uri.withAppendedPath(collection, String.valueOf(id)), null, null);
                    }
                } catch (Exception ignored) {}

                ContentValues values = new ContentValues();
                values.put(MediaStore.MediaColumns.DISPLAY_NAME, fileName);
                values.put(MediaStore.MediaColumns.MIME_TYPE, mime);
                values.put(MediaStore.MediaColumns.RELATIVE_PATH, relDir);
                values.put(MediaStore.MediaColumns.IS_PENDING, 1);

                ContentResolver resolver = ctx.getContentResolver();
                Uri uri = resolver.insert(collection, values);
                if (uri == null) return "ERR:MediaStore insert returned null";

                try (InputStream in = new FileInputStream(srcFile);
                     OutputStream out = resolver.openOutputStream(uri)) {
                    if (out == null) {
                        resolver.delete(uri, null, null);
                        return "ERR:Failed to open output stream";
                    }
                    byte[] buf = new byte[16384];
                    int len;
                    while ((len = in.read(buf)) > 0) out.write(buf, 0, len);
                } catch (Exception e) {
                    resolver.delete(uri, null, null);
                    return "ERR:" + e.getMessage();
                }

                ContentValues done = new ContentValues();
                done.put(MediaStore.MediaColumns.IS_PENDING, 0);
                resolver.update(uri, done, null, null);
                return "SAVED";
            } else {
                File base = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS);
                File dir = sub.isEmpty() ? new File(base, "nHentaiPlus") : new File(new File(base, "nHentaiPlus"), sub);
                if (!dir.exists()) dir.mkdirs();
                File dst = new File(dir, fileName);
                try (InputStream in = new FileInputStream(srcFile);
                     OutputStream out = new FileOutputStream(dst)) {
                    byte[] buf = new byte[16384];
                    int len;
                    while ((len = in.read(buf)) > 0) out.write(buf, 0, len);
                }
                MediaScannerConnection.scanFile(ctx, new String[]{dst.getAbsolutePath()}, new String[]{mime}, null);
                return "SAVED";
            }
        } catch (Exception e) {
            return "ERR:" + e.getMessage();
        }
    }
}
