import { Head, useForm } from '@inertiajs/react';
import type { FormEvent } from 'react';

export default function Login() {
    const form = useForm({ email: '', password: '', remember: false });

    function submit(event: FormEvent) {
        event.preventDefault();
        form.post('/login');
    }

    return (
        <>
            <Head title="Log in" />
            <main style={{ maxWidth: 420, margin: '4rem auto', padding: '0 1.5rem' }}>
                <h1>Log in</h1>
                <form onSubmit={submit} style={{ display: 'grid', gap: '0.75rem' }}>
                    <input
                        type="email"
                        placeholder="Email"
                        value={form.data.email}
                        onChange={(e) => form.setData('email', e.target.value)}
                        required
                    />
                    <input
                        type="password"
                        placeholder="Password"
                        value={form.data.password}
                        onChange={(e) => form.setData('password', e.target.value)}
                        required
                    />
                    <button type="submit" disabled={form.processing}>
                        Log in
                    </button>
                </form>
            </main>
        </>
    );
}
