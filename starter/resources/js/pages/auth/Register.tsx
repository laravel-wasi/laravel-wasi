import { Head, useForm } from '@inertiajs/react';
import type { FormEvent } from 'react';

export default function Register() {
    const form = useForm({ name: '', email: '', password: '' });

    function submit(event: FormEvent) {
        event.preventDefault();
        form.post('/register');
    }

    return (
        <>
            <Head title="Register" />
            <main style={{ maxWidth: 420, margin: '4rem auto', padding: '0 1.5rem' }}>
                <h1>Create an account</h1>
                <form onSubmit={submit} style={{ display: 'grid', gap: '0.75rem' }}>
                    <input
                        type="text"
                        placeholder="Name"
                        value={form.data.name}
                        onChange={(e) => form.setData('name', e.target.value)}
                        required
                    />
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
                        Register
                    </button>
                </form>
            </main>
        </>
    );
}
