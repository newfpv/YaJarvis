package local.yajarvis;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.webkit.*;
import android.widget.Toast;

public final class PanelActivity extends Activity {
    private WebView web;
    private ValueCallback<Uri[]> pending;
    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == 7 && pending != null) {
            Uri uri = result == RESULT_OK && data != null ? data.getData() : null;
            pending.onReceiveValue(uri != null && "content".equals(uri.getScheme()) ? new Uri[] {uri} : null);
            pending = null;
        }
    }
    @Override
    public void onCreate(Bundle b) {
        super.onCreate(b);
        if (!StationService.ready) {
            Toast.makeText(this, "Сначала запустите ассистента", Toast.LENGTH_LONG).show();
            finish();
            return;
        }
        String base = StationService.base;
        web = new WebView(this);
        web.setBackgroundColor(0xff111418);
        web.setOnApplyWindowInsetsListener((v, i) -> {
            v.setPadding(i.getSystemWindowInsetLeft(), i.getSystemWindowInsetTop(),
                i.getSystemWindowInsetRight(), i.getSystemWindowInsetBottom());
            return i;
        });
        setContentView(web);
        web.getSettings().setJavaScriptEnabled(true);
        web.getSettings().setDomStorageEnabled(true);
        web.getSettings().setAllowFileAccess(false);
        web.getSettings().setAllowContentAccess(false);
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(
                WebView w, ValueCallback<Uri[]> callback, FileChooserParams params) {
                if (pending != null)
                    pending.onReceiveValue(null);
                pending = callback;
                Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                                  .setType("application/zip")
                                  .addCategory(Intent.CATEGORY_OPENABLE);
                try {
                    startActivityForResult(pick, 7);
                } catch (android.content.ActivityNotFoundException e) {
                    pending = null;
                    return false;
                }
                return true;
            }
        });
        web.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView w, WebResourceRequest req) {
                Uri u = req.getUrl();
                if (u.toString().startsWith(base + "/"))
                    return false;
                if ("https".equals(u.getScheme())) {
                    try {
                        startActivity(new Intent(Intent.ACTION_VIEW, u));
                    } catch (android.content.ActivityNotFoundException ignored) {
                    }
                }
                return true;
            }
        });
        CookieManager.getInstance().setCookie(
            base, "yj_embedded=" + StationService.webview + "; HttpOnly; SameSite=Strict; Path=/", ok -> {
                if (!isFinishing() && !isDestroyed() && ok)
                    web.loadUrl(base + "/");
            });
    }
    @Override
    public void onBackPressed() {
        if (web != null && web.canGoBack())
            web.goBack();
        else
            super.onBackPressed();
    }
    @Override
    protected void onPause() {
        CookieManager.getInstance().flush();
        super.onPause();
    }
    @Override
    protected void onDestroy() {
        if (pending != null)
            pending.onReceiveValue(null);
        if (web != null)
            web.destroy();
        super.onDestroy();
    }
}
