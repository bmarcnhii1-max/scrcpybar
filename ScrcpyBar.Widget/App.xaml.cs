using System;
using System.Threading.Tasks;
using Windows.ApplicationModel;
using Windows.ApplicationModel.Activation;
using Windows.UI.Xaml;
using Windows.UI.Xaml.Controls;
using Microsoft.Gaming.XboxGameBar;

namespace ScrcpyBar.Widget
{
    sealed partial class App : Application
    {
        public App()
        {
            this.UnhandledException += (s, e) =>
            {
                // Must announce handling, otherwise the process still dies after
                // the file write and the user loses context.
                e.Handled = true;
                try
                {
                    string path = System.IO.Path.Combine(Windows.Storage.ApplicationData.Current.LocalFolder.Path, "crash.txt");
                    var crashInfo = new System.IO.FileInfo(path);
                    if (crashInfo.Exists && crashInfo.Length > 1_000_000)
                    {
                        // Cap like widget.log: a recurring exception must not fill the profile.
                        string oldPath = path + ".old";
                        if (System.IO.File.Exists(oldPath)) { System.IO.File.Delete(oldPath); }
                        System.IO.File.Move(path, oldPath);
                    }
                    System.IO.File.AppendAllText(
                        path,
                        $"{DateTime.Now:O}\n{e.Message}\n{e.Exception}\n{e.Exception?.StackTrace}\n---\n",
                        new System.Text.UTF8Encoding(false));
                }
                catch { }
            };
            this.InitializeComponent();
            this.Suspending += OnSuspending;
        }

        protected override void OnLaunched(LaunchActivatedEventArgs e)
        {
            Frame rootFrame = Window.Current.Content as Frame;
            if (rootFrame == null)
            {
                rootFrame = new Frame();
                Window.Current.Content = rootFrame;
            }

            if (rootFrame.Content == null)
            {
                rootFrame.Navigate(typeof(WidgetPage), null);
            }

            // After Navigate: restoring before it hit a null Content and never ran.
            // The Game Bar activation path (OnActivated) restores the same way.
            if (e.PreviousExecutionState == ApplicationExecutionState.Terminated)
            {
                (rootFrame.Content as WidgetPage)?.RestoreLyrics();
            }
            Window.Current.Activate();
        }

        protected override void OnActivated(IActivatedEventArgs args)
        {
            XboxGameBarWidgetActivatedEventArgs widgetArgs = null;
            if (args.Kind == ActivationKind.Protocol)
            {
                var protocolArgs = args as IProtocolActivatedEventArgs;
                if (protocolArgs != null && protocolArgs.Uri.Scheme.Equals("ms-gamebarwidget", StringComparison.OrdinalIgnoreCase))
                {
                    widgetArgs = args as XboxGameBarWidgetActivatedEventArgs;
                }
            }

            if (widgetArgs != null)
            {
                Frame rootFrame = Window.Current.Content as Frame;
                if (rootFrame == null)
                {
                    rootFrame = new Frame();
                    Window.Current.Content = rootFrame;
                }

                rootFrame.Navigate(typeof(WidgetPage), widgetArgs);
                (rootFrame.Content as WidgetPage)?.RestoreLyrics();
            }

            // Activation always needs a visible window: without Activate() a
            // non-GameBar launch shows an empty window and never exits.
            Window.Current.Activate();
        }

        private void OnSuspending(object sender, SuspendingEventArgs e)
        {
            var deferral = e.SuspendingOperation.GetDeferral();
            try
            {
                // Persist the panel state instead of dropping it on the floor.
                if (Window.Current.Content is Frame frame && frame.Content is WidgetPage page)
                {
                    page.PersistLyrics();
                }
            }
            catch { }
            finally
            {
                deferral.Complete();
            }
        }
    }
}
