import React from 'react';
import { RotateCw, AlertTriangle } from 'lucide-react';
import './ErrorBoundary.css';

/**
 * Around a view, a crash is contained: the panel shows the error and the rest of
 * the app, SSH sessions included, carries on. `fullScreen` is for the root,
 * where nothing is left to go back to but a reload.
 */
class ErrorBoundary extends React.Component {
    constructor(props) {
        super(props);
        this.state = { hasError: false, error: null, errorInfo: null };
    }

    static getDerivedStateFromError(error) {
        return { hasError: true, error };
    }

    componentDidCatch(error, errorInfo) {
        console.error("Uncaught error:", error, errorInfo);
        this.setState({ errorInfo });
    }

    handleRetry = () => {
        this.setState({ hasError: false, error: null, errorInfo: null });
    };

    handleRestart = () => {
        window.location.reload();
    };

    render() {
        if (!this.state.hasError) return this.props.children;

        const { fullScreen } = this.props;
        return (
            <div className={`error-boundary ${fullScreen ? "full-screen" : ""}`} role="alert">
                <div className="error-card">
                    <div className="error-icon">
                        <AlertTriangle size={32} />
                    </div>
                    <h2>{fullScreen ? "Application Error" : "This panel stopped working"}</h2>
                    <p>
                        {fullScreen
                            ? "Something went wrong and the application could not recover. If this persists, please check the logs."
                            : "The rest of the app and your connections are still running."}
                    </p>
                    <div className="error-detail">
                        {this.state.error?.toString()}
                        <br />
                        <span>{this.state.errorInfo?.componentStack?.slice(0, 300)}...</span>
                    </div>
                    <button
                        type="button"
                        className="error-action"
                        onClick={fullScreen ? this.handleRestart : this.handleRetry}
                    >
                        <RotateCw size={18} />
                        {fullScreen ? "Restart Application" : "Try again"}
                    </button>
                </div>
            </div>
        );
    }
}

export default ErrorBoundary;
