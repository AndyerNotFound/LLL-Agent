package lll.agent.wfadnf;

import android.app.Application;

import com.google.android.material.color.DynamicColors;

/**
 * 应用入口。唯一职责：Android 12+ 上把 Material You 动态取色套到所有 Activity 上；
 * 低版本自动退回主题里自带的那套 M3 基线配色。
 */
public class LllApp extends Application {

    @Override
    public void onCreate() {
        super.onCreate();
        DynamicColors.applyToActivitiesIfAvailable(this);
    }
}
