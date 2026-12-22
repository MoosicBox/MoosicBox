package com.hyperchad.egui;

import android.os.Bundle;
import android.view.KeyEvent;
import androidx.activity.OnBackPressedCallback;
import androidx.core.view.WindowCompat;
import com.google.androidgamesdk.GameActivity;

/**
 * The activity a HyperChad app drawn by the egui renderer runs in (the egui
 * toolkit): a GameActivity, for the soft keyboard's text input, whose
 * `android.app.lib_name` meta-data names the app's library.
 *
 * egui draws the whole window and knows nothing of system bar insets, so the
 * window stays clear of the bars (the app should target SDK 34, before
 * edge-to-edge became mandatory). Back goes back a page while the app has one,
 * and leaves the app on its first page.
 *
 * The app's library exports `android_main`, which hands the renderer its
 * `AndroidApp` and runs the app (`hyperchad_renderer_egui::android`).
 */
public class HyperChadEguiActivity extends GameActivity {
    /** Whether the app has a page to go back to; from the egui renderer. */
    private static native boolean canGoBack();

    /** Goes back a page on the app's next frame. */
    private static native void goBack();

    /** Presses Enter in the app on its next frame. */
    private static native void enter();

    /**
     * Goes to one of the app's pages (`/auth/callback?…`) on its next frame,
     * as following a link to it does: for a link the app was opened with.
     */
    protected static native void open(String url);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        WindowCompat.setDecorFitsSystemWindows(getWindow(), true);
        getOnBackPressedDispatcher().addCallback(this, new OnBackPressedCallback(true) {
            @Override
            public void handleOnBackPressed() {
                back();
            }
        });
    }

    private void back() {
        if (canGoBack()) {
            goBack();
        } else {
            // The first page: leave the app, as Android's own back does for a
            // launcher's activity, without finishing it (see onDestroy).
            moveTaskToBack(true);
        }
    }

    /**
     * winit makes one event loop per process: a finished activity's app can't
     * start again in the same process, so it ends the process with it.
     */
    @Override
    protected void onDestroy() {
        super.onDestroy();
        if (isFinishing()) {
            android.os.Process.killProcess(android.os.Process.myPid());
        }
    }

    /**
     * GameActivity's text input connection would take the back key first (to
     * close the keyboard): send it to the back dispatcher instead.
     */
    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        if (event.getKeyCode() == KeyEvent.KEYCODE_BACK) {
            if (event.getAction() == KeyEvent.ACTION_UP && !event.isCanceled()) {
                getOnBackPressedDispatcher().onBackPressed();
            }
            return true;
        }
        // Likewise Enter, which would only reach GameTextInput's editor action.
        if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER
                || event.getKeyCode() == KeyEvent.KEYCODE_NUMPAD_ENTER) {
            if (event.getAction() == KeyEvent.ACTION_DOWN) {
                enter();
            }
            return true;
        }
        return super.dispatchKeyEvent(event);
    }

    /** The soft keyboard's action key (Go, Done): Enter, for the app. */
    @Override
    public void onEditorAction(int action) {
        enter();
    }
}
